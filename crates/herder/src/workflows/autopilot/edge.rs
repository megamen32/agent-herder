//! Durable state primitives for the future discovery edge. No scheduler is enabled.
use super::{CasToken, ChatRecord, DiscoveryEdge, Start, cas_decision};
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

    fn compare_and_set(&self, record: &ChatRecord, expected_version: CasToken) -> io::Result<bool> {
        if record.profile != self.profile || record.chat != self.chat {
            return Err(io::Error::other("autopilot chat identity mismatch"));
        }
        save_chat(&self.application.workflows, &self.selected.name, record, expected_version, Some(self.selected.revision))
    }

    fn admit(&self, start: &Start) -> io::Result<String> {
        if start.manual_key != super::manual_key(self.profile, self.chat, &start.command_id) {
            return Err(io::Error::other("autopilot manual key mismatch"));
        }
        let args = serde_json::json!({"profile": self.profile, "chat": self.chat, "start": start});
        let request_key = format!("{}:manual:{}", self.selected.name, crate::workflows::digest(start.manual_key.as_bytes()));
        let _guard = self.application.workflows.lock.lock().map_err(crate::workflows::lock_error)?;
        let _file_guard = self.application.workflows.lock_file()?;
        let file = self.application.workflows.read()?;
        crate::workflows::check_state_lifetime(&file, &self.selected.name, Some(self.selected.revision))?;
        if let Some(job) = self.application.jobs.list()?.into_iter().find(|job| job.kind == "workflow" && job.request_key == request_key) {
            let metadata = job.metadata.as_ref().ok_or_else(|| io::Error::other("workflow_request_key_conflict"))?;
            let lifetime = file.deleted_workflow_revisions.get(&self.selected.name).copied();
            if !super::retry_matches(metadata, &args, lifetime) {
                return Err(io::Error::other("workflow_request_key_conflict"));
            }
            return Ok(job.id);
        }
        drop(_file_guard);
        drop(_guard);
        self.application.start_selected_workflow(self.selected.clone(), args, None, Some(start.manual_key.clone()))
            .map(|job| job.id).map_err(io::Error::other)
    }
}

fn key(profile: &str, chat: &str) -> String {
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
    let mut file = repository.read()?;
    crate::workflows::check_state_lifetime(&file, workflow, definition_revision)?;
    let previous = file.state.iter().find(|state| state.workflow == workflow && state.key == key);
    let identity = serde_json::to_string(&(workflow, &key)).map_err(io::Error::other)?;
    let base_revision = previous.map_or_else(|| file.state_revisions.get(&identity).copied().unwrap_or(0), |state| state.revision);
    let current = CasToken { revision: base_revision, existed: previous.is_some(), lifetime: file.deleted_workflow_revisions.get(workflow).copied() };
    if cas_decision(expected, current) != Some(record.version) { return Ok(false); }
    if let Some(candidate) = &record.roles {
        if record.active.is_none() { return Err(io::Error::other("autopilot roles require an active run")); }
        let previous_roles = previous.map(|state| {
            if state.secret { return Err(io::Error::other("autopilot chat state is secret")); }
            serde_json::from_value::<ChatRecord>(state.value.clone()).map(|chat| chat.roles).map_err(io::Error::other)
        }).transpose()?.flatten();
        if super::roles::needs_reservation_check(previous_roles.as_ref(), Some(candidate)) {
            let mut reserved = Vec::new();
            for state in file.state.iter().filter(|state| state.key.starts_with("autopilot/chat/") && !(state.workflow == workflow && state.key == key)) {
                if state.secret { return Err(io::Error::other("autopilot chat state is secret")); }
                let other: ChatRecord = serde_json::from_value(state.value.clone()).map_err(io::Error::other)?;
                if let Some(roles) = other.roles { reserved.push(roles); }
            }
            let borrowed: Vec<_> = reserved.iter().map(|roles| roles.roles()).collect();
            if !super::roles::roles_available(&candidate.roles(), &borrowed) { return Ok(false); }
        }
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
