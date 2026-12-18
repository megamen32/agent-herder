//! Production `Edges` for the live step. Imperative shell only: every decision is a pure
//! function below, and each effect calls an existing function (docs/design/autopilot-glue.md).
//! Methods whose existing function cannot be reached from a chat step answer with an explicit
//! error instead of a guess; the executor never resends on those errors.
use super::{ask_queue::Ask, live::Edges};
use crate::adapters::browser::BrowserSubmitError;
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive;
use crate::application::browser_chat_parent::BrowserMcp;
use crate::workflows::{WorkflowApplication, digest};
use std::sync::Arc;

pub const NOT_WIRED_ASK: &str =
    "ask not wired: workflow ask() runs only inside a workflow run, there is no standalone entry";
pub const NOT_WIRED_CALLBACK: &str =
    "callback not wired: McpTaskServer::callback_deliver has no handle in the autopilot step";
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
pub fn send_outcome(result: Result<(), BrowserSubmitError>) -> Result<(), String> {
    match result {
        Ok(()) => Ok(()),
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
    /// so a missing tab is reported and nothing is opened.
    pub async fn send(&self, key: &str, text: &str) -> Result<(), String> {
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
        let result = reader.send_guarded(text, key).await;
        reader.close().await;
        send_outcome(result.map(|_| ()))
    }
}

impl Edges for Production<'_> {
    async fn enqueue(&self, _ask: &Ask) -> Result<(), String> {
        Err(NOT_WIRED_ASK.into())
    }

    async fn deliver(&self, key: &str, text: &str) -> Result<(), String> {
        self.chat.send(key, text).await
    }

    async fn notify(&self, key: &str, text: &str) -> Result<(), String> {
        self.chat.send(key, text).await
    }

    async fn callback(&self, _key: &str, _thread: &str, _reason: &str) -> Result<(), String> {
        Err(NOT_WIRED_CALLBACK.into())
    }

    /// Effect: the existing cancel path for the admitted run of `run_key`. A run that was never
    /// admitted has nothing to stop.
    async fn stop(&self, run_key: &str, _reason: &str) -> Result<(), String> {
        let jobs = self.app.jobs.list().map_err(|error| error.to_string())?;
        let Some(job) = jobs
            .iter()
            .find(|job| is_run_job(&job.kind, &job.request_key, self.workflow, run_key))
        else {
            return Ok(());
        };
        self.app.jobs.cancel(&job.id).map_err(|error| error.to_string())?;
        self.app.cancel(&job.id);
        Ok(())
    }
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
