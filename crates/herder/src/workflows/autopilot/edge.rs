//! Durable state primitives for the future discovery edge. No scheduler is enabled.
use super::{ChatRecord, DiscoveryEdge, Start};
use crate::workflows::{WorkflowApplication, WorkflowRepository};
use std::io;

pub struct WorkflowEdge<'a> {
    pub application: &'a WorkflowApplication,
    pub workflow: &'a str,
    pub source: &'a str,
    pub profile: &'a str,
    pub chat: &'a str,
}

impl DiscoveryEdge for WorkflowEdge<'_> {
    type Error = io::Error;

    fn load(&self, profile: &str, chat: &str) -> io::Result<Option<ChatRecord>> {
        load_chat(&self.application.workflows, self.workflow, profile, chat)
    }

    fn compare_and_set(&self, record: &ChatRecord, expected_version: u64) -> io::Result<bool> {
        if record.profile != self.profile || record.chat != self.chat {
            return Err(io::Error::other("autopilot chat identity mismatch"));
        }
        save_chat(&self.application.workflows, self.workflow, record, expected_version)
    }

    fn admit(&self, start: &Start) -> io::Result<String> {
        if start.manual_key != super::manual_key(self.profile, self.chat, &start.command_id) {
            return Err(io::Error::other("autopilot manual key mismatch"));
        }
        let args = serde_json::json!({"profile": self.profile, "chat": self.chat, "start": start});
        self.application.admit_workflow_run(self.workflow.into(), self.source.into(), args, None, Some(start.manual_key.clone()), None)
            .map(|job| job.id).map_err(io::Error::other)
    }
}

fn key(profile: &str, chat: &str) -> String {
    let bytes = serde_json::to_vec(&(profile, chat)).expect("strings serialize");
    format!("autopilot/chat/{}", crate::workflows::digest(&bytes))
}

pub fn load_chat(repository: &WorkflowRepository, workflow: &str, profile: &str, chat: &str) -> io::Result<Option<ChatRecord>> {
    let key = key(profile, chat);
    let Some(state) = repository.list_state(workflow)?.into_iter().find(|state| state.key == key) else { return Ok(None) };
    let record: ChatRecord = serde_json::from_value(state.value.ok_or_else(|| io::Error::other("autopilot chat state is secret"))?).map_err(io::Error::other)?;
    if record.version != state.revision || record.profile != profile || record.chat != chat {
        return Err(io::Error::other("autopilot chat state identity or revision mismatch"));
    }
    Ok(Some(record))
}

pub fn save_chat(repository: &WorkflowRepository, workflow: &str, record: &ChatRecord, expected: u64) -> io::Result<bool> {
    if record.version != expected.checked_add(1).ok_or_else(|| io::Error::other("autopilot revision overflow"))? {
        return Err(io::Error::other("autopilot revision must advance by one"));
    }
    let value = serde_json::to_value(record).map_err(io::Error::other)?;
    let key = key(&record.profile, &record.chat);
    let _guard = repository.lock.lock().map_err(crate::workflows::lock_error)?;
    let _file_guard = repository.lock_file()?;
    let mut file = repository.read()?;
    let previous = file.state.iter().find(|state| state.workflow == workflow && state.key == key);
    if previous.map_or(0, |state| state.revision) != expected { return Ok(false); }
    let writer = if previous.is_some_and(|state| state.last_writer_key == "autopilot-cas-a") { "autopilot-cas-b" } else { "autopilot-cas-a" };
    match WorkflowRepository::apply_state_write(&mut file, workflow, &key, value, false, None, Some(expected), None, writer, None, false) {
        Ok((state, changed)) => {
            if state.revision != record.version { return Err(io::Error::other("autopilot state lifetime changed")); }
            if changed { repository.write(&file)?; }
            Ok(changed)
        },
        Err(error) if error.kind() == io::ErrorKind::InvalidInput && error.to_string() == "workflow state revision conflict" => Ok(false),
        Err(error) => Err(error),
    }
}
