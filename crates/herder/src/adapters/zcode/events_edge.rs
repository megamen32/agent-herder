//! Native listener edge for AHAP `subscribeEvents`: one dedicated WebSocket per
//! subscription on its own thread. Decisions live in `events`; this file only
//! reads, calls and forwards. Sessions that become active later are registered
//! through `Registrar` before their native send, so their first events are not lost.
//! Every failure ends the listener with a `process.disconnected` event (fail open),
//! never a panic.
use super::archive;
use super::connection::{ZcodeConnection, ZcodeInstance};
use super::events::{self, LISTEN_CHANNEL, LISTEN_EVENT};
use crate::adapters::ahap_contract::HarnessEvent;
use crate::adapters::ahap_dispatch::connection::Input;
use chrono::{SecondsFormat, Utc};
use serde_json::json;
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::mpsc::{self, Sender},
    time::Duration,
};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

const IO: Duration = Duration::from_secs(5);
const NATIVE_AGENT: &str = "zcode-agent";

/// Sink shared with the stdio loop: `None` ends it, events are forwarded.
pub type Tx = Sender<Option<io::Result<Input>>>;

/// One session to listen to, and where the outcome is reported.
struct Register {
    session: String,
    done: Sender<bool>,
}

/// Stdio-side handle: asks the listener edge to listen to a session before a send.
#[derive(Clone)]
pub struct Registrar(UnboundedSender<Register>);

impl Registrar {
    /// Blocks until the session is listened to (or was already). Fail open: when the
    /// edge is gone or slow, `false` is returned and the write still proceeds.
    pub fn ensure(&self, session: &str) -> bool {
        let (done, outcome) = mpsc::channel();
        self.0
            .send(Register {
                session: session.to_owned(),
                done,
            })
            .is_ok()
            && outcome.recv_timeout(IO * 2).unwrap_or(false)
    }
}

pub fn spawn(
    instance: ZcodeInstance,
    tasks: PathBuf,
    native: PathBuf,
    sessions: Vec<String>,
    tx: Tx,
) -> Registrar {
    let (register, registrations) = unbounded_channel();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            emit(
                &tx,
                events::disconnected(&now(), Some("runtime unavailable")),
            );
            return;
        };
        rt.block_on(run(instance, &tasks, &native, sessions, &tx, registrations));
    });
    Registrar(register)
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// False once the stdio loop has gone away; the listener then stops.
fn emit(tx: &Tx, event: HarnessEvent) -> bool {
    tx.send(Some(Ok(Input::Event(event)))).is_ok()
}

async fn run(
    instance: ZcodeInstance,
    tasks: &Path,
    native: &Path,
    sessions: Vec<String>,
    tx: &Tx,
    mut registrations: UnboundedReceiver<Register>,
) {
    let mut conn = match ZcodeConnection::open(instance).await {
        Ok(conn) => conn,
        Err(_) => {
            emit(
                tx,
                events::disconnected(&now(), Some("native connection unavailable")),
            );
            return;
        }
    };
    let mut listeners: HashMap<u64, String> = HashMap::new();
    for id in sessions {
        if let Some(listener) = listen(&mut conn, tasks, native, &id).await {
            listeners.insert(listener, id);
        }
    }
    if !emit(tx, events::connected(&now())) {
        return;
    }
    loop {
        tokio::select! {
            fired = conn.next_fire() => match fired {
                Ok((listener, payload)) => {
                    let Some(session) = listeners.get(&listener) else {
                        continue;
                    };
                    if let Some(event) = events::normalize(session, &payload, &now()) {
                        super::ahap_projection::note_event(tasks, native, &event);
                        if !emit(tx, event) {
                            return;
                        }
                    }
                }
                Err(_) => {
                    emit(tx, events::disconnected(&now(), Some("listener closed")));
                    return;
                }
            },
            Some(request) = registrations.recv() => {
                let known: Vec<String> = listeners.values().cloned().collect();
                let registered = if events::needs_listener(&known, &request.session) {
                    match listen(&mut conn, tasks, native, &request.session).await {
                        Some(listener) => {
                            listeners.insert(listener, request.session.clone());
                            true
                        }
                        None => false,
                    }
                } else {
                    known.contains(&request.session)
                };
                let _ = request.done.send(registered);
            }
        }
    }
}

/// Starts one listener from the current native event sequence, so only later
/// events are forwarded. A session that cannot be resolved is skipped.
async fn listen(conn: &mut ZcodeConnection, tasks: &Path, native: &Path, id: &str) -> Option<u64> {
    let target = archive::locate(tasks, native, id).ok()?;
    let workspace = archive::workspace(&target);
    let mut probe = workspace.clone();
    probe["sessionId"] = json!(id);
    probe["runtimePolicy"] = json!("existing-only");
    probe["messageLimit"] = json!(1);
    let snapshot = conn
        .request(NATIVE_AGENT, "readSession", json!([probe]), IO)
        .await
        .ok()?;
    let baseline = events::baseline_seq(&snapshot.payload);
    conn.listen(
        LISTEN_CHANNEL,
        LISTEN_EVENT,
        events::listen_args(id, &workspace, baseline),
    )
    .await
    .ok()
}
