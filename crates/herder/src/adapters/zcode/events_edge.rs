//! Native listener edge for AHAP `subscribeEvents`: one dedicated WebSocket per
//! subscription on its own thread. Decisions live in `events`; this file only
//! reads, calls and forwards. Every failure ends the listener with a
//! `process.disconnected` event (fail open), never a panic.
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
    sync::mpsc::Sender,
    time::Duration,
};

const IO: Duration = Duration::from_secs(5);
const NATIVE_AGENT: &str = "zcode-agent";

/// Sink shared with the stdio loop: `None` ends it, events are forwarded.
pub type Tx = Sender<Option<io::Result<Input>>>;

pub fn spawn(
    instance: ZcodeInstance,
    tasks: PathBuf,
    native: PathBuf,
    sessions: Vec<String>,
    tx: Tx,
) {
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
        rt.block_on(run(instance, &tasks, &native, sessions, &tx));
    });
}

fn now() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// False once the stdio loop has gone away; the listener then stops.
fn emit(tx: &Tx, event: HarnessEvent) -> bool {
    tx.send(Some(Ok(Input::Event(event)))).is_ok()
}

async fn run(instance: ZcodeInstance, tasks: &Path, native: &Path, sessions: Vec<String>, tx: &Tx) {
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
        match conn.next_fire().await {
            Ok((listener, payload)) => {
                let Some(session) = listeners.get(&listener) else {
                    continue;
                };
                if let Some(event) = events::normalize(session, &payload, &now())
                    && !emit(tx, event)
                {
                    return;
                }
            }
            Err(_) => {
                emit(tx, events::disconnected(&now(), Some("listener closed")));
                return;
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
