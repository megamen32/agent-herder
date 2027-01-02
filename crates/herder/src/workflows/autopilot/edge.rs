//! Durable state primitives of the discovery edge: the chat record CAS and the admission of a
//! claimed start as a chat-run job. The decisions are in `chat_run`, `stop_receipt` and `roles`.
use super::{CasToken, ChatRecord, DiscoveryEdge, Start, cas_decision, chat_run, stop_receipt};
use crate::workflows::{WorkflowApplication, WorkflowDefinition, WorkflowRepository};
use std::io;

pub struct WorkflowEdge<'a> {
    pub application: &'a WorkflowApplication,
    pub selected: WorkflowDefinition,
    pub profile: &'a str,
    pub chat: &'a str,
}

impl DiscoveryEdge for WorkflowEdge<'_> {
    type Error = io::Error;

    fn load(&self, profile: &str, chat: &str) -> io::Result<(ChatRecord, CasToken)> {
        load_chat(&self.application.workflows, &self.selected.name, profile, chat, Some(self.selected.revision))
    }

    fn prepare_tick(&self, record: &mut ChatRecord, now_ms: u64) -> io::Result<bool> {
        super::restart_clock::prepare(self.application, record, now_ms)
    }

    fn compare_and_set(&self, record: &ChatRecord, expected_version: CasToken) -> io::Result<bool> {
        if record.profile != self.profile || record.chat != self.chat {
            return Err(io::Error::other("autopilot chat identity mismatch"));
        }
        save_chat(&self.application.workflows, &self.selected.name, record, expected_version, Some(self.selected.revision))
    }

    /// Starts the chat-run job of `start`, or returns the job that already serves it. The run is
    /// keyed by the start's manual key, so a retry after a crash never starts a second job.
    fn admit(&self, start: &Start) -> io::Result<String> {
        if start.manual_key != super::manual_key(self.profile, self.chat, &start.command_id) {
            return Err(io::Error::other("autopilot manual key mismatch"));
        }
        let args = chat_run::args(self.profile, self.chat, start);
        let request_key = chat_run::request_key(&start.manual_key);
        let _guard = self.application.workflows.lock.lock().map_err(crate::workflows::lock_error)?;
        let _file_guard = self.application.workflows.lock_file()?;
        let file = self.application.workflows.read()?;
        crate::workflows::check_state_lifetime(&file, &self.selected.name, Some(self.selected.revision))?;
        let existing = self.application.jobs.find("workflow", &request_key)?;
        if let Some(job) = existing {
            let metadata = job.metadata.as_ref().ok_or_else(|| io::Error::other("workflow_request_key_conflict"))?;
            let lifetime = file.deleted_workflow_revisions.get(chat_run::CHAT_RUN).copied();
            if !super::retry_matches(metadata, &args, lifetime) {
                return Err(io::Error::other("workflow_request_key_conflict"));
            }
            return Ok(job.id);
        }
        drop(_file_guard);
        drop(_guard);
        // A new run needs the discovery definition that admitted it to be current: the same check
        // `admit_selected` makes under the store lock before it starts the job.
        self.application
            .workflows
            .admit_selected(self.selected.clone(), None, |_| {
                self.application.start_run_with_request_key(chat_run::CHAT_RUN.into(), chat_run::CHAT_RUN_SOURCE.into(), args, None, Some(start.manual_key.clone()))
            })
            .map_err(io::Error::other)?
            .map(|job| job.id)
            .ok_or_else(|| io::Error::other("workflow_automation_disabled"))
    }
}

pub(super) fn key(profile: &str, chat: &str) -> String {
    let bytes = serde_json::to_vec(&(profile, chat)).expect("strings serialize");
    format!("autopilot/chat/{}", crate::workflows::digest(&bytes))
}

pub fn load_chat(repository: &WorkflowRepository, workflow: &str, profile: &str, chat: &str, definition_revision: Option<u64>) -> io::Result<(ChatRecord, CasToken)> {
    let key = key(profile, chat);
    let file = repository.read()?;
    crate::workflows::check_state_lifetime(&file, workflow, definition_revision)?;
    let lifetime = file.deleted_workflow_revisions.get(workflow).copied();
    let Some(state) = file.state.iter().find(|state| state.workflow == workflow && state.key == key) else {
        let identity = serde_json::to_string(&(workflow, &key)).map_err(io::Error::other)?;
        let mut record = ChatRecord::new(profile, chat);
        record.version = file.state_revisions.get(&identity).copied().unwrap_or(0);
        let token = CasToken { revision: record.version, existed: false, lifetime };
        return Ok((record, token));
    };
    if state.secret { return Err(io::Error::other("autopilot chat state is secret")); }
    let record: ChatRecord = serde_json::from_value(state.value.clone()).map_err(io::Error::other)?;
    if record.version != state.revision || record.profile != profile || record.chat != chat {
        return Err(io::Error::other("autopilot chat state identity or revision mismatch"));
    }
    let token = CasToken { revision: record.version, existed: true, lifetime };
    Ok((record, token))
}

pub fn save_chat(repository: &WorkflowRepository, workflow: &str, record: &ChatRecord, expected: CasToken, definition_revision: Option<u64>) -> io::Result<bool> {
    if record.version != expected.revision.checked_add(1).ok_or_else(|| io::Error::other("autopilot revision overflow"))? {
        return Err(io::Error::other("autopilot revision must advance by one"));
    }
    let value = serde_json::to_value(record).map_err(io::Error::other)?;
    let key = key(&record.profile, &record.chat);
    let _guard = repository.lock.lock().map_err(crate::workflows::lock_error)?;
    let _file_guard = repository.lock_file()?;
    let mut file = repository.read_to_change()?;
    crate::workflows::check_state_lifetime(&file, workflow, definition_revision)?;
    let previous = file.state.iter().find(|state| state.workflow == workflow && state.key == key);
    let identity = serde_json::to_string(&(workflow, &key)).map_err(io::Error::other)?;
    let base_revision = previous.map_or_else(|| file.state_revisions.get(&identity).copied().unwrap_or(0), |state| state.revision);
    let current = CasToken { revision: base_revision, existed: previous.is_some(), lifetime: file.deleted_workflow_revisions.get(workflow).copied() };
    if cas_decision(expected, current) != Some(record.version) { return Ok(false); }
    let previous_roles = if record.roles.is_some() { previous.map(|state| {
            if state.secret { return Err(io::Error::other("autopilot chat state is secret")); }
            serde_json::from_value::<ChatRecord>(state.value.clone()).map(|chat| chat.roles).map_err(io::Error::other)
        }).transpose()?.flatten() } else { None };
    let reserved: Vec<_> = file.state.iter().filter(|state| !(state.workflow == workflow && state.key == key))
        .filter_map(|state| super::roles::reservation_entry(&state.key, &state.value, state.secret)).collect();
    match super::roles::save_decision(stop_receipt::keeps_roles(record), previous_roles.as_ref(), record.roles.as_ref(), &reserved) {
        super::roles::SaveDecision::Save => {},
        super::roles::SaveDecision::Conflict => return Ok(false),
        super::roles::SaveDecision::Error => return Err(io::Error::other("autopilot roles require an active run")),
    }
    let writer = if previous.is_some_and(|state| state.last_writer_key == "autopilot-cas-a") { "autopilot-cas-b" } else { "autopilot-cas-a" };
    let current_revision = previous.map_or(0, |state| state.revision);
    match WorkflowRepository::apply_state_write(&mut file, workflow, &key, value, false, None, Some(current_revision), None, writer, None, false) {
        Ok((state, changed)) => {
            if state.revision != record.version { return Err(io::Error::other("autopilot state lifetime changed")); }
            if changed { repository.write(&file)?; }
            Ok(changed)
        },
        Err(error) if error.kind() == io::ErrorKind::InvalidInput && error.to_string() == "workflow state revision conflict" => Ok(false),
        Err(error) => Err(error),
    }
}
