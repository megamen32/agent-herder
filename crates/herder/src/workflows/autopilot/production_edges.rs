//! Production `Edges` for the live step. Imperative shell only: every decision is a pure
//! function below, and each effect calls an existing function (docs/design/autopilot-glue.md).
//! Methods whose existing function cannot be reached from a chat step answer with an explicit
//! error instead of a guess; the executor never resends on those errors.
use super::{ask_queue::Ask, effect_receipt::receipt_id, live::Edges, production_ask, production_callback};
use crate::adapters::browser::BrowserSubmitError;
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive;
use crate::application::browser_chat_parent::BrowserMcp;
use crate::workflows::{WorkflowApplication, digest};
use std::sync::Arc;

pub const NO_TAB: &str = "chat tab is not open; nothing was sent";

/// The open chat that Deliver and Notify write into. Built at the process edge.
pub struct Chat {
    pub mcp: Arc<dyn BrowserMcp + Send + Sync>,
    pub identity: CdpTargetIdentity,
    pub profile: String,
    pub account: String,
    pub chat: String,
}

pub struct Production<'a> {
    pub chat: Chat,
    pub app: &'a WorkflowApplication,
    /// Name of the workflow whose admitted runs carry the manual keys.
    pub workflow: &'a str,
}

/// Pure: the outcome of one guarded send as the step reports it. Only `Unknown` asks for
/// reconciliation by key; nothing here authorises a second send.
pub fn send_outcome<T>(result: Result<T, BrowserSubmitError>) -> Result<T, String> {
    match result {
        Ok(value) => Ok(value),
        Err(BrowserSubmitError::BeforeSend) => Err("not sent: refused before the send".into()),
        Err(BrowserSubmitError::Refused(_)) => Err("not sent: refused by the chat page".into()),
        Err(BrowserSubmitError::Unknown) => {
            Err("unknown outcome: reconcile by delivery key, do not resend".into())
        }
    }
}

/// Pure: the request key `workflows::app_admit` derives for a run admitted with `manual_key`.
pub fn run_request_key(workflow: &str, run_key: &str) -> String {
    format!("{workflow}:manual:{}", digest(run_key.as_bytes()))
}

/// Pure: whether a job record is the admitted run of `run_key`.
pub fn is_run_job(kind: &str, request_key: &str, workflow: &str, run_key: &str) -> bool {
    kind == "workflow" && request_key == run_request_key(workflow, run_key)
}

impl Chat {
    /// Effect: one guarded send into the already open tab. `observe` never creates a tab,
    /// so a missing tab is reported and nothing is opened. The send future of the chat adapter
    /// is not `Send`, so it runs on its own thread with its own runtime; this future only awaits
    /// the outcome, which keeps the job that calls it spawnable. The answer is the id of the
    /// user message the chat accepted (`send_guarded` returns the conversation id and that id).
    pub async fn send(&self, key: &str, text: &str) -> Result<Option<String>, String> {
        let job = ChatSend {
            mcp: self.mcp.clone(),
            identity: self.identity.clone(),
            profile: self.profile.clone(),
            account: self.account.clone(),
            chat: self.chat.clone(),
            key: key.to_owned(),
            text: text.to_owned(),
        };
        let (outcome, received) = tokio::sync::oneshot::channel();
        std::thread::Builder::new()
            .name("autopilot-send".into())
            .spawn(move || {
                let _ = outcome.send(job.run());
            })
            .map_err(|error| error.to_string())?;
        received.await.map_err(|_| "chat send ended without an outcome".to_owned())?
    }
}

/// Owned inputs of one send, so the thread that performs it is `'static` and `Send`.
struct ChatSend {
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    identity: CdpTargetIdentity,
    profile: String,
    account: String,
    chat: String,
    key: String,
    text: String,
}

impl ChatSend {
    fn run(self) -> Result<Option<String>, String> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|error| error.to_string())?;
        runtime.block_on(async {
            let observed = passive::observe(
                self.mcp.clone(),
                self.identity.clone(),
                &self.profile,
                &self.chat,
                &self.account,
            )
            .await
            .map_err(|error| format!("chat tab unavailable: {error:?}"))?;
            let Some(mut reader) = observed else {
                return Err(NO_TAB.into());
            };
            let result = reader.send_guarded(&self.text, &self.key).await;
            reader.close().await;
            send_outcome(result.map(|(_, message)| message)).map(|message| receipt_id(Some(message)))
        })
    }
}

impl Edges for Production<'_> {
    /// Effect: admit the ask as a standalone `agent.ask` run, serialized per session.
    async fn enqueue(&self, ask: &Ask) -> Result<(), String> {
        production_ask::admit_ask(self.app, ask)
    }

    async fn deliver(&self, key: &str, text: &str) -> Result<Option<String>, String> {
        self.chat.send(key, text).await
    }

    async fn notify(&self, key: &str, text: &str) -> Result<Option<String>, String> {
        self.chat.send(key, text).await
    }

    /// Effect: wake the Claude parent thread through the workflow host's deliver port.
    async fn callback(&self, key: &str, thread: &str, text: &str) -> Result<(), String> {
        production_callback::deliver(self.app, key, thread, text).await
    }

    /// Effect: the existing cancel path for the admitted run of `run_key`. A run that was never
    /// admitted has nothing to stop.
    async fn stop(&self, run_key: &str, reason: &str) -> Result<(), String> {
        stop_admitted_run(self.app, self.workflow, run_key, reason)
    }
}

/// Effect: cancels the admitted run of `run_key` of `workflow`, if it was ever admitted. Shared by
/// the browser and the session transports.
pub fn stop_admitted_run(app: &WorkflowApplication, workflow: &str, run_key: &str, reason: &str) -> Result<(), String> {
    // The cancel below does not carry the reason; the log keeps it for the job that ends as cancelled.
    crate::application::log_queue::line(format!("[autopilot {run_key}] run stopped: {reason}"));
    let jobs = app.jobs.live().map_err(|error| error.to_string())?;
    let Some(job) = jobs.iter().find(|job| is_run_job(&job.kind, &job.request_key, workflow, run_key)) else {
        return Ok(());
    };
    app.jobs.cancel(&job.id).map_err(|error| error.to_string())?;
    app.cancel(&job.id);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::browser::Refusal;
    use crate::application::completion::ParentSinkError;
    use serde_json::{Value, json};
    use std::sync::Mutex;

    #[test]
    fn autopilot_send_outcome_table() {
        let cases: [(Result<(), BrowserSubmitError>, Result<(), &str>); 4] = [
            (Ok(()), Ok(())),
            (Err(BrowserSubmitError::BeforeSend), Err("not sent: refused before the send")),
            (Err(BrowserSubmitError::Refused(Refusal::Click)), Err("not sent: refused by the chat page")),
            (Err(BrowserSubmitError::Unknown), Err("unknown outcome: reconcile by delivery key, do not resend")),
        ];
        for (result, expected) in cases {
            assert_eq!(send_outcome(result), expected.map_err(str::to_owned));
        }
    }

    #[test]
    fn autopilot_run_job_matching_table() {
        let key = run_request_key("wf", "autopilot:abc");
        let cases = [
            ("workflow", key.as_str(), "wf", "autopilot:abc", true),
            ("workflow", key.as_str(), "wf", "autopilot:other", false),
            ("workflow", key.as_str(), "other", "autopilot:abc", false),
            ("native", key.as_str(), "wf", "autopilot:abc", false),
            ("workflow", "wf:manual:0", "wf", "autopilot:abc", false),
        ];
        for (kind, request, workflow, run, expected) in cases {
            assert_eq!(is_run_job(kind, request, workflow, run), expected, "{kind} {request} {run}");
        }
    }

    /// Fake browser: records every tool call and reports an empty tab list.
    #[derive(Default)]
    struct NoTabs(Mutex<Vec<(String, Value)>>);

    impl BrowserMcp for NoTabs {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.0.lock().unwrap().push((tool.into(), args));
            Ok(json!({"tabs": []}))
        }
    }

    fn block<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
    }

    #[test]
    fn autopilot_send_without_open_tab_lists_only_and_opens_nothing() {
        let mcp = Arc::new(NoTabs::default());
        let chat = Chat {
            mcp: mcp.clone(),
            identity: CdpTargetIdentity {
                node_id: "n".into(),
                instance_id: "i".into(),
                browser_context_id: "c".into(),
                target_id: "t".into(),
            },
            profile: "maha".into(),
            account: "acct".into(),
            chat: "chat-1".into(),
        };
        let result = block(chat.send("delivery-key", "fix"));
        assert_eq!(result, Err(NO_TAB.to_owned()));
        let calls = mcp.0.lock().unwrap();
        assert!(!calls.is_empty());
        assert!(calls.iter().all(|(tool, args)| tool == "browser_tabs" && args["action"] == "list"));
    }
}
