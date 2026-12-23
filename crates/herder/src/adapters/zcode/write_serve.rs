//! Writer half of the combined ZCode AHAP binary. One lease store and one generation
//! per process; decisions come from `write_route`, and this edge only sequences I/O.
//! Queue and steer go to the Writer; the synchronous `queue: false` path goes to
//! `send_sync` inside the lease journal's fence (`Store::send`), so it leaves the same
//! journal evidence as the Writer. Writes are declared only when the human-stop hold
//! source is wired; without it the process serves reads only (no silent write on stop).
//! The hold is read from the human-stop store on every check; a store that cannot be
//! read refuses the send with its reason.
use super::ahap_config::Config;
use super::human_stop::{self, Hold};
use super::connection::queue::QueueSubscription;
use super::connection::queue::delivery::{Crash, Drafts, Writer, hash, key};
use super::connection::{ZcodeConnection, ZcodeInstance};
use super::create::ZcodeCreateTransport;
use super::send_sync::{self, Gate, Outcome};
use super::write_route::{self, Plan, Reject, Settle};
use crate::adapters::ahap_dispatch::{Call, Fault};
use crate::application::adapter_lease::{Journal, Store};
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};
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
const ATTACHMENTS_PENDING: &str =
    "Вложения пока не подключены к записи ZCode: команда не отправлена.";
const NO_WRITER_CONTRACT: &str =
    "AHAP_ZCODE_STATE_DIR and AHAP_ZCODE_LEASE_GENERATION are required for writes";
const STORE_UNREADABLE: &str = "AHAP_ZCODE_STATE_DIR is not an existing directory";
const HOLD_UNWIRED: &str =
    "human-stop hold source is not wired to this process: writes disabled";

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
        Reject::Attachments => refused(ATTACHMENTS_PENDING),
        Reject::Invalid => DENIED,
    }
}

fn refused(reason: &str) -> Fault {
    Fault {
        data: Some(json!({"reason": reason})),
        ..DENIED
    }
}

pub struct Writes {
    instance: ZcodeInstance,
    cwd: String,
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
        let cwd = config.cwd.to_str().ok_or(NO_WRITER_CONTRACT)?.to_owned();
        let store = Store::new(dir, &config.host, &instance.reference.instance_id)
            .map_err(|_| STORE_UNREADABLE)?;
        Ok(Self {
            instance,
            cwd,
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
        self.with_writer(|writer| writer.invoke(rt, drafts, call))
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

    fn with_writer<T>(&self, f: impl FnOnce(&Writer<'_>) -> T) -> T {
        let crash = |_: &str, _: &str| None::<Crash>;
        let stopped = |session: &str| self.stopped(session);
        let writer = Writer {
            instance: self.instance.clone(),
            cwd: &self.cwd,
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
        let journal = self.store.load().map_err(|_| DENIED)?;
        if !write_route::writable(journal.owner, journal.generation, self.generation) {
            return Err(DENIED);
        }
        let mut call = call.clone();
        let options = write_route::normalize_options(call.params.options.as_ref().unwrap_or(&Value::Null));
        let session = call.params.id.clone().unwrap_or_default();
        // A stopped chat costs no native read: the route refuses it on `held` alone.
        let held = self.held(&session)?;
        let permission = if held {
            None
        } else {
            rt.block_on(self.permission(&session))?
        };
        match write_route::plan(&options, held, permission.as_deref()).map_err(reject)? {
            Plan::Writer => {
                call.params.options = Some(options);
                self.with_writer(|writer| writer.invoke(rt, drafts, &call))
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
                self.sync(rt, &journal, &session, &gate, &input, &command, &content)
            }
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
        gate: &Gate<'_>,
        input: &str,
        command: &str,
        content: &str,
    ) -> Reply {
        let prefix = format!("send:{}:", hash(json!(input)));
        if journal.sessions.keys().any(|k| k.starts_with(&prefix)) {
            return Err(DENIED);
        }
        let journal_key = key(input, &self.cwd, &json!(command), &json!(content), &json!("sync"));
        let mut conn = rt.block_on(self.connect())?;
        let workspace = write_route::workspace(&self.cwd);
        let mut result = None;
        let settled = self.store.send(journal, session, &journal_key, || {
            let outcome = rt.block_on(send_sync::send(
                &mut conn,
                gate,
                &|session: &str| self.stopped(session),
                &workspace,
                session,
                command,
                content,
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
            (true, Some(outcome)) => sync_reply(outcome, input),
            (false, Some(_)) => Err(UNKNOWN),
            (_, None) => Err(DENIED),
        }
    }

    /// Loaded session runtime, read fresh; the pending-permission gate is decided from it.
    async fn permission(&self, session: &str) -> Result<Option<String>, Fault> {
        let mut sub = QueueSubscription::open(self.instance.clone(), Path::new(&self.cwd), session)
            .await
            .map_err(|_| DENIED)?;
        let loaded = sub.loaded().await;
        sub.close().await;
        let loaded = loaded.map_err(|_| DENIED)?;
        Ok(send_sync::pending_permission(&loaded).map(str::to_owned))
    }

    async fn connect(&self) -> Result<ZcodeConnection, Fault> {
        let mut conn = ZcodeConnection::open(self.instance.clone())
            .await
            .map_err(|_| DENIED)?;
        if conn.initialize(&self.cwd).await.is_err() {
            let _ = conn.close().await;
            return Err(DENIED);
        }
        Ok(conn)
    }
}

fn sync_reply(outcome: Outcome, input: &str) -> Reply {
    match outcome {
        Outcome::Admitted(admitted) => Ok(write_route::admitted(input, &admitted)),
        Outcome::Refused(reason) => Err(refused(&reason)),
        Outcome::Failed(message) if message == send_sync::OUTCOME_UNKNOWN => Err(UNKNOWN),
        Outcome::Failed(message) => Err(refused(&message)),
    }
}

#[cfg(test)]
mod tests;
