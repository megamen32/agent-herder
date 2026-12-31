//! Production `Edges` for the live step. Imperative shell only: every decision is a pure function, and each
//! effect calls an existing function (docs/design/autopilot-glue.md).
use super::{ask_queue::Ask, live::Edges, new_chat, production_ask, production_callback, session_edge};
use crate::auth::identity::ConnectionIdentity;
use crate::mcp::transport::ApplicationPort;
use crate::workflows::{WorkflowApplication, digest};
use std::sync::Arc;

/// The browser chat the steps of one run write into. The message goes through herder's own deliver call, as the
/// asks to the role chats do: one path into the page, with its receipts and its refusals.
pub struct Production<'a> {
    pub app: &'a WorkflowApplication,
    pub edge: &'a super::edge::WorkflowEdge<'a>,
    pub port: Arc<dyn ApplicationPort>,
    pub identity: ConnectionIdentity,
    /// The owner instance of the account's browser.
    pub instance: String,
    /// The id in the chat's address.
    pub chat: &'a str,
    /// Name of the workflow whose admitted runs carry the manual keys.
    pub workflow: &'a str,
}

/// Pure: the request key `workflows::app_admit` derives for a run admitted with `manual_key`.
pub fn run_request_key(workflow: &str, run_key: &str) -> String {
    format!("{workflow}:manual:{}", digest(run_key.as_bytes()))
}

/// Pure: whether a job record is the admitted run of `run_key`.
pub fn is_run_job(kind: &str, request_key: &str, workflow: &str, run_key: &str) -> bool {
    kind == "workflow" && request_key == run_request_key(workflow, run_key)
}

impl Production<'_> {
    /// Effect: one delivery into the session that holds the chat.
    async fn send(&self, key: &str, text: &str, model: Option<&str>) -> Result<Option<String>, String> {
        let session = session_edge::session_of_chat(self.port.as_ref(), &self.identity, &self.instance, self.chat).await?;
        session_edge::send(self.port.as_ref(), &self.identity, &session, key, text, model).await
    }
}

impl Edges for Production<'_> {
    /// Effect: admit the ask as a standalone `agent.ask` run, serialized per session.
    async fn enqueue(&self, ask: &Ask) -> Result<(), String> {
        production_ask::admit_ask(self.app, ask)
    }

    async fn reconcile(&self, ask: &Ask, now_ms: u64) -> Result<(), String> {
        production_ask::reconcile_ask(self.edge, self.port.as_ref(), &self.identity, ask, now_ms).await
    }

    async fn deliver(&self, key: &str, text: &str, model: Option<&str>) -> Result<Option<String>, String> {
        self.send(key, text, model).await
    }

    async fn notify(&self, key: &str, text: &str, model: Option<&str>) -> Result<Option<String>, String> {
        self.send(key, text, model).await
    }

    /// Effect: tell the parent thread how the run ended.
    async fn callback(&self, key: &str, thread: &str, text: &str) -> Result<(), String> {
        production_callback::deliver(self.app, self.port.as_ref(), key, thread, text).await
    }

    /// Effect: the existing cancel path for the admitted run of `run_key`. A run that was never
    /// admitted has nothing to stop.
    async fn stop(&self, run_key: &str, reason: &str) -> Result<(), String> {
        stop_admitted_run(self.app, self.workflow, run_key, reason)
    }

    async fn open(&self, key: &str, text: &str, model: Option<&str>) -> Result<(), String> {
        new_chat::create(self.port.as_ref(), &self.identity, &self.instance, key, text, model).await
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
}
