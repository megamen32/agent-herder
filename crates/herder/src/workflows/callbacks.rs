use super::*;

pub trait WorkflowCompletionReader: Send + Sync {
    fn harness(&self) -> &str {
        manifest::DEFAULT
    }

    /// Locally configured effort for a fresh child, when the adapter knows it.
    fn configured_effort(&self, _model: &str) -> Option<String> {
        None
    }

    fn model_at_create(&self) -> bool {
        manifest::caps(self.harness()).model_at_create
    }

    /// Legacy native admission requires the native port, not a harness name from AHAP.
    fn local_native_workflow_turns(&self, selected: Option<&str>) -> bool {
        super::effort::native_dispatch(selected, false)
    }

    fn observe(
        &self,
        native_session_id: &str,
        _turn_id: Option<&str>,
        last_message_id: Option<&str>,
    ) -> AskObservation {
        AskObservation {
            outcome: self.completion(native_session_id, last_message_id),
            ..AskObservation::default()
        }
    }

    fn completion(
        &self,
        native_session_id: &str,
        last_message_id: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String>;
    fn mutation_finished(&self, native_session_id: &str, _request_key: &str) -> bool {
        matches!(self.completion(native_session_id, None), Ok(Some(_)))
    }

    /// Answers a question that the child asked inside its running turn. Only a
    /// reader that reports a `native_question` needs it.
    fn answer_form(&self, _native_session_id: &str, _form_id: &str, _field: &str, _text: &str) -> FormReply {
        FormReply::Closed
    }
}

pub trait WorkflowCallback: Send + Sync {
    fn send(&self, session_id: &str, text: &str, input_id: &str) -> Result<Value, String>;
}

pub struct CloudWorkflowCallback;

impl WorkflowCallback for CloudWorkflowCallback {
    fn send(&self, session_id: &str, text: &str, input_id: &str) -> Result<Value, String> {
        use crate::application::claude_web_parent::CloudSessionSender;

        crate::application::browser_chat_parent::CloudCallbackSender::default()
            .send_message(session_id, text, input_id)
            .map_err(|error| error.message)
    }
}

pub trait WorkflowCreateResolver: Send + Sync {
    fn resolve_create<'a>(&'a self, task_id: &'a str) -> ApplicationFuture<'a>;
}

/// Reaches every owner instance of this process, so an `ask` route step can
/// run on another harness (for example a Codex workflow falling back to
/// OpenCode). Set once by the multi-owner server; a single-owner process has none.
pub(crate) static FLEET: OnceLock<Arc<dyn ApplicationPort>> = OnceLock::new();

pub fn attach_fleet(port: Arc<dyn ApplicationPort>) -> bool {
    FLEET.set(port).is_ok()
}
