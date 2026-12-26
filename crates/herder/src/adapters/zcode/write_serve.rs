//! Writer half of the combined ZCode AHAP binary. One lease store and one generation
//! per process; decisions come from `write_route`, and this edge only sequences I/O.
//! Queue and steer go to the Writer; the synchronous `queue: false` path goes to
//! `send_sync` inside the lease journal's fence (`Store::send`), so it leaves the same
//! journal evidence as the Writer. Writes are declared only when the human-stop hold
//! source is wired; without it the process serves reads only (no silent write on stop).
//! The hold is read from the human-stop store on every check; a store that cannot be
//! read refuses the send with its reason.
use super::ahap_config::Config;
use super::directory::bare;
use super::cold_continuation::{self, Probe};
use super::cold_handoff::send::Settled;
use super::cold_handoff::{self, Handoff, plan::Verdict};
use super::human_stop::{self, Hold};
use super::connection::queue::QueueSubscription;
use super::connection::queue::delivery::{Crash, Drafts, Writer, cold_key, hash, key};
use super::connection::{ZcodeConnection, ZcodeConnectionError, ZcodeInstance};
use super::create::ZcodeCreateTransport;
use super::send_attachments;
use super::send_sync::{self, Gate, Outcome};
use super::write_route::{self, Live, Plan, Reject, Residency, Settle};
use crate::adapters::ahap_dispatch::{Call, Fault};
use crate::application::adapter_lease::{Journal, Step, Store, abandoned_create};
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::runtime::Runtime;

/// Writer methods the combined profile advertises. Their presence in the profile is
/// the only thing that makes the process a writer.
pub const METHODS: &[&str] = &[
    "createSession",
    "sendMessage",
    "cancelTurn",
    "getMessageAdmission",
];

const DENIED: Fault = Fault {
    code: -32000,
    message: "ZCode precondition failed",
    data: None,
};
const UNKNOWN: Fault = Fault {
    code: -32001,
    message: "UNKNOWN: do not retry ZCode mutation",
    data: None,
};
const NO_WRITER_CONTRACT: &str =
    "AHAP_ZCODE_STATE_DIR and AHAP_ZCODE_LEASE_GENERATION are required for writes";
const STORE_UNREADABLE: &str = "AHAP_ZCODE_STATE_DIR is not an existing directory";
const HOLD_UNWIRED: &str =
    "human-stop hold source is not wired to this process: writes disabled";
const COLD_ENVELOPE: &str =
    "ZCode запрос не проходит проверку конверта холодной отправки: команда не отправлена.";
const INVALID: Fault = Fault {
    code: -32602,
    message: "Invalid params",
    data: None,
};
const UNFENCED: &str =
    "ZCode журнал изменился во время проверки: команда не отправлена.";

/// The cold Queue handoff is wired in this process (`cold_handoff::send`). The observer
/// advertises the cold read, and `nativeAutomaticContinuation`, only together with it.
pub const COLD_WIRED: bool = true;


type Reply = Result<Value, Fault>;

/// What the writer contract reads from the filesystem and from the wiring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts {
    pub state_dir_is_dir: bool,
    pub hold_wired: bool,
}

/// Pure writer contract: every condition must hold, or the process serves reads only.
pub fn contract(config: &Config, facts: Facts) -> Result<(), &'static str> {
    if config.state_dir.is_none() || config.generation.is_none() {
        return Err(NO_WRITER_CONTRACT);
    }
    if !facts.state_dir_is_dir {
        return Err(STORE_UNREADABLE);
    }
    if !facts.hold_wired {
        return Err(HOLD_UNWIRED);
    }
    Ok(())
}

fn reject(rejection: Reject) -> Fault {
    match rejection {
        Reject::Route(reason) => refused(&reason),
        Reject::Invalid => DENIED,
    }
}

fn refused(reason: &str) -> Fault {
    Fault {
        data: Some(json!({"reason": reason})),
        ..DENIED
    }
}

/// A cold handoff verdict as the AHAP fault: a refusal is not submitted, an unknown outcome
/// is UNKNOWN and must not be retried.
fn verdict_fault(verdict: Verdict) -> Fault {
    match verdict {
        Verdict::Refused(reason) => refused(&reason),
        Verdict::Unknown(reason) => Fault {
            data: Some(json!({"reason": reason})),
            ..UNKNOWN
        },
    }
}

/// A runner that starts replaces a dead one: the owner reaps the old process first. A create the
/// old one was killed in would otherwise refuse every later write. Best effort: a journal that
/// does not settle keeps refusing with its reason.
fn close_abandoned_create(store: &Store, generation: u64) {
    if let Ok(journal) = store.load()
        && let Some(closed) = abandoned_create(&journal, generation)
        && store.reconcile(&journal, || Ok(closed)).is_ok()
    {
        eprintln!("herder_zcode_ahap: closed a create left unknown by the previous runner");
    }
}

pub struct Writes {
    instance: ZcodeInstance,
    /// The process cwd: the fallback of a session that no draft or native row names.
    default_cwd: String,
    /// The cwd of every session this process created. A draft leaves `Drafts` once a send takes
    /// it, and this keeps its directory for the sends after it.
    created: Mutex<HashMap<String, String>>,
    native: PathBuf,
    store: Store,
    generation: u64,
    pin: Option<String>,
    hold: Hold,
}

impl Writes {
    /// Fail open: an unmet contract names its reason, and the caller serves reads only.
    /// `hold` is the human-stop source; `None` means no source is wired to this process.
    pub fn open(
        config: &Config,
        instance: ZcodeInstance,
        hold: Option<Hold>,
    ) -> Result<Self, &'static str> {
        let facts = Facts {
            state_dir_is_dir: config.state_dir.as_deref().is_some_and(Path::is_dir),
            hold_wired: hold.is_some(),
        };
        contract(config, facts)?;
        let dir = config.state_dir.as_deref().ok_or(NO_WRITER_CONTRACT)?;
        let generation = config.generation.ok_or(NO_WRITER_CONTRACT)?;
        let hold = hold.ok_or(HOLD_UNWIRED)?;
        let default_cwd = config.cwd.to_str().ok_or(NO_WRITER_CONTRACT)?.to_owned();
        let store = Store::new(dir, &config.host, &instance.reference.instance_id)
            .map_err(|_| STORE_UNREADABLE)?;
        close_abandoned_create(&store, generation);
        Ok(Self {
            instance,
            default_cwd,
            created: Mutex::new(HashMap::new()),
            native: config.native_db.clone(),
            store,
            generation,
            pin: config.create_model.clone(),
            hold,
        })
    }

    pub fn handles(&self, method: &str) -> bool {
        METHODS.contains(&method)
    }

    pub fn invoke(&self, rt: &Runtime, drafts: &mut Drafts, call: &Call) -> Reply {
        if call.method() == "sendMessage" {
            return self.send(rt, drafts, call);
        }
        let cwd = self.call_cwd(drafts, call)?;
        let reply = self.with_writer(&cwd, |writer| writer.invoke(rt, drafts, call));
        if let Some(id) = reply.as_ref().ok().and_then(|v| v["id"].as_str()) {
            self.created.lock().unwrap().insert(id.to_owned(), cwd);
        }
        reply
    }

    /// The cwd a Writer call runs in: a create names its own directory, every other call runs in
    /// the directory of its session.
    fn call_cwd(&self, drafts: &Drafts, call: &Call) -> Result<String, Fault> {
        if call.method() == "createSession" {
            let named = call.params.options.as_ref().and_then(|o| o["cwd"].as_str());
            return Ok(named.unwrap_or(&self.default_cwd).to_owned());
        }
        let session = call.params.id.as_deref().unwrap_or_default();
        self.session_cwd(drafts, session, call.params.cwd.as_deref())
    }

    /// The directory of one session: its draft, else its native row, else the default. A cwd the
    /// caller names must be that directory; a mismatch is refused before any native call.
    fn session_cwd(&self, drafts: &Drafts, session: &str, requested: Option<&str>) -> Result<String, Fault> {
        let draft = drafts.get(session).map(|(_, _, cwd, _)| cwd.clone());
        let created = self.created.lock().unwrap().get(session).cloned();
        let native = native_directory(&self.native, session);
        write_route::session_cwd(draft.or(created).as_deref(), native.as_deref(), &self.default_cwd, requested)
            .map_err(|reason| refused(&reason))
    }

    /// Hold for one session. A source that cannot be read refuses with its reason.
    fn held(&self, session: &str) -> Result<bool, Fault> {
        (self.hold)(session).map_err(|reason| refused(&reason))
    }

    /// Hold as a plain predicate for the Writer and the sync edge. An unreadable
    /// source counts as held, so nothing is written while the stop state is unknown.
    fn stopped(&self, session: &str) -> bool {
        human_stop::blocks(&(self.hold)(session))
    }

    fn with_writer<T>(&self, cwd: &str, f: impl FnOnce(&Writer<'_>) -> T) -> T {
        let crash = |_: &str, _: &str| None::<Crash>;
        let stopped = |session: &str| self.stopped(session);
        let writer = Writer {
            instance: self.instance.clone(),
            cwd,
            native: &self.native,
            lease: &self.store,
            generation: self.generation,
            pin: self.pin.as_deref(),
            stopped: &stopped,
            crash: &crash,
        };
        f(&writer)
    }

    fn send(&self, rt: &Runtime, drafts: &mut Drafts, call: &Call) -> Reply {
        let shape = call.params.options.as_ref().unwrap_or(&Value::Null);
        if !write_route::delivery_shape(shape) {
            return Err(INVALID);
        }
        let journal = self.store.load().map_err(|_| DENIED)?;
        if !write_route::writable(journal.owner, journal.generation, self.generation) {
            return Err(DENIED);
        }
        let mut call = call.clone();
        let options = write_route::normalize_options(call.params.options.as_ref().unwrap_or(&Value::Null));
        let session = call.params.id.clone().unwrap_or_default();
        let cwd = self.session_cwd(drafts, &session, call.params.cwd.as_deref())?;
        // A stopped chat costs no native read: the route refuses it on `held` alone.
        let held = self.held(&session)?;
        let live = if held {
            Live::Ready(None)
        } else {
            rt.block_on(self.live(&session, &cwd))
        };
        let (load, permission) = live.split();
        let plan = write_route::plan(&options, held, permission.as_deref()).map_err(reject)?;
        match write_route::residency(load, COLD_WIRED, &plan) {
            Residency::Refused(reason) => Err(refused(reason)),
            Residency::ColdHandoff => self.cold(rt, &journal, &session, &options, &cwd),
            Residency::Live => match plan {
                Plan::Writer => {
                    call.params.options = Some(options);
                    self.with_writer(&cwd, |writer| writer.invoke(rt, drafts, &call))
                }
                Plan::Sync {
                    input,
                    content,
                    command,
                } => {
                    let gate = Gate {
                        held,
                        permission: permission.as_deref(),
                    };
                    self.sync(rt, &journal, &session, &cwd, &gate, &input, &command, &content)
                }
            },
        }
    }

    /// Cold Queue handoff, fenced. The send is recorded under the request's envelope key before
    /// the session is restored, so a closed journal costs no lifecycle call. A proven refusal
    /// before the boundary clears the mark; an unknown outcome stays pending.
    fn cold(&self, rt: &Runtime, journal: &Journal, session: &str, options: &Value, cwd: &str) -> Reply {
        let input = options["inputId"].as_str().unwrap_or_default();
        let mark = cold_key(options, session, cwd).ok_or_else(|| refused(COLD_ENVELOPE))?;
        if cold_handoff::send::repeats(&journal.sessions, input) {
            if journal.pending.as_deref() != Some(&mark)
                && journal.sessions.get(&mark).is_some_and(|owner| owner == session)
                && let Some(saved) = journal.receipts.get(&mark)
                && let Ok(receipt) = serde_json::from_str::<Value>(saved)
                && receipt["ok"] == true
                && receipt["admitted"] == true
                && receipt["inputId"] == input
            {
                return Ok(receipt);
            }
            return Err(refused(write_route::REPEATED_INPUT));
        }
        cold_handoff::send::gate(
            journal.owner,
            journal.generation,
            journal.phase,
            journal.pending.as_deref(),
            self.generation,
        )
        .map_err(|reason| refused(&reason))?;
        // Attachments are checked before the mark and the boundary: a refusal here is proven.
        send_attachments::check(&options["images"]).map_err(|error| refused(&send_attachments::refusal_reason(&error)))?;
        let mut outcome = None;
        let fenced = self.store.send(journal, session, &mark, || {
            let result = self.cold_attempt(rt, journal, session, options, cwd);
            let receipt = match &result {
                Ok(reply) => Ok(reply.to_string()),
                Err(_) => Err(io::Error::other("cold send not accepted")),
            };
            outcome = Some(result);
            receipt
        });
        match cold_handoff::send::settle_fence(fenced.is_ok(), outcome) {
            Settled::Accepted(reply) => Ok(self.with_writer(cwd, |writer| writer.confirmed(session, input, &mark, reply))),
            Settled::Absent(reason) => Err(self.absent(&mark, &reason)),
            Settled::Pending(verdict) => Err(verdict_fault(verdict)),
            Settled::Unfenced => Err(refused(UNFENCED)),
        }
    }

    /// The effect inside the fence: `prepare` restores the session under the lease, then the
    /// queued write runs on that lease. Refusals before the boundary are `Verdict::Refused`.
    fn cold_attempt(&self, rt: &Runtime, journal: &Journal, session: &str, options: &Value, cwd: &str) -> Result<Value, Verdict> {
        let handoff = Handoff {
            native: &self.native,
            instance: self.instance.clone(),
            held: &|id: &str| self.stopped(id),
        };
        let prepared = rt.block_on(cold_handoff::prepare(
            &handoff,
            session,
            COLD_WIRED,
            write_route::cold_request(options),
        ))?;
        self.with_writer(cwd, |writer| cold_handoff::send::run(writer, rt, journal, prepared, options))
    }

    /// A proven refusal before the boundary: the mark is cleared, so the same input can be
    /// repeated. When the clear itself fails the mark stays, and the outcome is unknown.
    fn absent(&self, mark: &str, reason: &str) -> Fault {
        let cleared = self.store.load().and_then(|journal| {
            self.store
                .reconcile(&journal, || Ok(Step::ConfirmedAbsent { input: mark.to_owned() }))
        });
        match cleared {
            Ok(_) => refused(reason),
            Err(error) => verdict_fault(Verdict::Unknown(format!(
                "{reason} Отметку снять не удалось ({error}): повтор запрещён."
            ))),
        }
    }

    /// Synchronous send inside the journal fence. A definitive outcome is recorded;
    /// an ambiguous one stays pending for `getMessageAdmission` and is never repeated.
    #[allow(clippy::too_many_arguments)]
    fn sync(
        &self,
        rt: &Runtime,
        journal: &Journal,
        session: &str,
        cwd: &str,
        gate: &Gate<'_>,
        input: &str,
        command: &str,
        content: &str,
    ) -> Reply {
        let prefix = format!("send:{}:", hash(json!(input)));
        if journal.sessions.keys().any(|k| k.starts_with(&prefix)) {
            return Err(DENIED);
        }
        let journal_key = key(input, cwd, &json!(command), &json!(content), &json!("sync"));
        let mut conn = rt.block_on(self.connect(cwd))?;
        let workspace = write_route::workspace(cwd);
        let mut result = None;
        let settled = self.store.send(journal, session, &journal_key, || {
            let outcome = rt.block_on(send_sync::send_and_await(
                &mut conn,
                gate,
                &|session: &str| self.stopped(session),
                &workspace,
                session,
                command,
                content,
                send_sync::TURN_START_BUDGET,
            ));
            let settle = write_route::settle(&outcome);
            result = Some(outcome);
            match settle {
                Settle::Record(receipt) => Ok(receipt),
                Settle::Pending => Err(io::Error::other("sync outcome pending")),
            }
        });
        let _ = rt.block_on(conn.close());
        match (settled.is_ok(), result) {
            (true, Some(outcome)) => {
                // The native command is the normalized one that `sendPrompt` carried.
                let receipt=send_sync::native::user_message_for_outcome(&self.native,session,command,&outcome);
                sync_reply(outcome,input,receipt)
            }
            (false, Some(_)) => Err(UNKNOWN),
            (_, None) => Err(DENIED),
        }
    }

    /// Residency of the session, read fresh. A runtime that is not ready marks a cold session;
    /// the pending-permission text comes from a loaded runtime. Opening the subscription on a
    /// loaded or a not-ready session crosses no lifecycle boundary (it only reads).
    async fn live(&self, session: &str, cwd: &str) -> Live {
        match QueueSubscription::open(self.instance.clone(), Path::new(cwd), session).await {
            Err(ZcodeConnectionError::RemoteRpcError(message))
                if matches!(
                    cold_continuation::probe_from_remote_error(&message),
                    Probe::RuntimeNotReady
                ) =>
            {
                Live::NotReady
            }
            Err(_) => Live::Unreadable,
            Ok(mut sub) => {
                let loaded = sub.loaded().await;
                sub.close().await;
                match loaded {
                    Ok(loaded) => Live::Ready(send_sync::pending_permission(&loaded).map(str::to_owned)),
                    Err(_) => Live::Unreadable,
                }
            }
        }
    }

    async fn connect(&self, cwd: &str) -> Result<ZcodeConnection, Fault> {
        let mut conn = ZcodeConnection::open(self.instance.clone())
            .await
            .map_err(|_| DENIED)?;
        if conn.initialize(cwd).await.is_err() {
            let _ = conn.close().await;
            return Err(DENIED);
        }
        Ok(conn)
    }
}

/// The session's directory in the native store, read only. `None` when the store or the row is
/// absent, so the caller falls back to its default.
fn native_directory(db: &Path, session: &str) -> Option<String> {
    let db = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.query_row("select directory from session where id=?1", [session], |row| row.get::<_, String>(0))
        .ok()
        .map(|path| bare(&path).to_owned())
}

/// The sync reply. An admitted input carries its native user message id when the local store
/// has it; a turn that failed after admission is a refusal that says it was admitted.
fn sync_reply(outcome: Outcome, input: &str, native_message: Option<String>) -> Reply {
    match outcome {
        Outcome::Admitted(admitted) => {
            let mut reply = write_route::admitted(input, &admitted);
            if let Some(id) = native_message {
                reply["nativeInputMessageId"] = json!(id);
            }
            Ok(reply)
        }
        Outcome::Pending(admitted) => {
            let mut reply = write_route::admitted(input, &admitted);
            reply["pending"] = json!(true);
            Ok(reply)
        }
        Outcome::TurnFailed(message) => {
            let mut data = json!({"reason":message,"admitted":true,"nonRetryable":true});
            if let Some(id) = native_message {
                data["nativeInputMessageId"] = json!(id);
                data["inputId"] = json!(input);
            }
            Err(Fault { data:Some(data), ..DENIED })
        },
        Outcome::Refused(reason) => Err(refused(&reason)),
        Outcome::Failed(message) if message == send_sync::OUTCOME_UNKNOWN => Err(UNKNOWN),
        Outcome::Failed(message) => Err(refused(&message)),
    }
}

#[cfg(test)]
mod tests;
