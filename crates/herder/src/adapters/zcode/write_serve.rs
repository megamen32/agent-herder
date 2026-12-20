//! Writer half of the combined ZCode AHAP binary. One lease store and one generation
//! per process; decisions come from `write_route`, and this edge only sequences I/O.
//! Queue and steer go to the Writer; the synchronous `queue: false` path goes to
//! `send_sync`. Until the stop-hold and supervisor crash sources reach this process,
//! both report not held and no crash, so the Writer's own gates are the only ones.
use super::ahap_config::Config;
use super::connection::queue::QueueSubscription;
use super::connection::queue::delivery::{Crash, Drafts, Writer};
use super::connection::{ZcodeConnection, ZcodeInstance};
use super::create::ZcodeCreateTransport;
use super::send_plan::Route;
use super::send_sync::{self, Gate, Outcome};
use super::write_route;
use crate::adapters::ahap_dispatch::{Call, Fault};
use crate::application::adapter_lease::Store;
use serde_json::{Value, json};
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

type Reply = Result<Value, Fault>;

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
}

impl Writes {
    /// Fail open: an error names the missing contract, and the caller serves reads only.
    pub fn open(config: &Config, instance: ZcodeInstance) -> Result<Self, &'static str> {
        let (Some(dir), Some(generation)) = (config.state_dir.as_deref(), config.generation) else {
            return Err(NO_WRITER_CONTRACT);
        };
        let cwd = config.cwd.to_str().ok_or(NO_WRITER_CONTRACT)?.to_owned();
        let store = Store::new(dir, &config.host, &instance.reference.instance_id)
            .map_err(|_| STORE_UNREADABLE)?;
        Ok(Self {
            instance,
            cwd,
            native: config.native_db.clone(),
            store,
            generation,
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

    fn with_writer<T>(&self, f: impl FnOnce(&Writer<'_>) -> T) -> T {
        let stopped = |_: &str| false;
        let crash = |_: &str, _: &str| None::<Crash>;
        let writer = Writer {
            instance: self.instance.clone(),
            cwd: &self.cwd,
            native: &self.native,
            lease: &self.store,
            generation: self.generation,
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
        let options = call.params.options.as_ref().unwrap_or(&Value::Null);
        let session = call.params.id.as_deref().unwrap_or_default();
        let permission = rt.block_on(self.permission(session))?;
        let route = write_route::route(options, false, permission.as_deref())
            .map_err(|r| refused(r.reason()))?;
        if options["images"]
            .as_array()
            .is_some_and(|items| !items.is_empty())
        {
            return Err(refused(ATTACHMENTS_PENDING));
        }
        match route {
            Route::Queue | Route::Steer => {
                self.with_writer(|writer| writer.invoke(rt, drafts, call))
            }
            Route::Sync => {
                let input = options["inputId"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .ok_or(DENIED)?;
                let content = options["message"]
                    .as_str()
                    .filter(|m| !m.trim().is_empty())
                    .ok_or(DENIED)?;
                let command = write_route::command_input(&options["origin"], input);
                let outcome = rt.block_on(self.prompt(session, &command, content))?;
                sync_reply(outcome, input)
            }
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

    async fn prompt(&self, session: &str, command: &str, content: &str) -> Result<Outcome, Fault> {
        let mut conn = ZcodeConnection::open(self.instance.clone())
            .await
            .map_err(|_| DENIED)?;
        if conn.initialize(&self.cwd).await.is_err() {
            let _ = conn.close().await;
            return Err(DENIED);
        }
        let gate = Gate {
            held: false,
            permission: None,
        };
        let outcome = send_sync::send(
            &mut conn,
            &gate,
            &write_route::workspace(&self.cwd),
            session,
            command,
            content,
        )
        .await;
        let _ = conn.close().await;
        Ok(outcome)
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
