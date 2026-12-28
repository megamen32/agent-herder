//! Persisted workflow data model: definitions, triggers, automations and state entries.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::io;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowTrigger {
    pub webhook: Option<serde_json::Value>,
    pub cron: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<WorkflowResourceTrigger>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowResourceTrigger {
    pub target: String,
    pub uri: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    pub name: String,
    pub source: String,
    pub triggers: Option<Vec<WorkflowTrigger>>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
    /// True only for the definitions compiled into the binary.
    #[serde(default)]
    pub builtin: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRevision {
    pub name: String,
    pub source: String,
    pub triggers: Option<Vec<WorkflowTrigger>>,
    pub revision: u64,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowAutomation {
    pub automation_ref: String,
    pub workflow: String,
    pub trigger: WorkflowTrigger,
    pub enabled: bool,
    pub revision: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub next_fire_at_ms: Option<u64>,
    #[serde(default)]
    pub last_fired_at_ms: Option<u64>,
    #[serde(default)]
    pub last_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockDefinition {
    pub name: String,
    pub source: String,
    pub signature: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowStateView {
    pub workflow: String,
    pub key: String,
    pub value: Option<Value>,
    pub metadata: Option<Value>,
    pub secret: bool,
    pub redacted: bool,
    pub secret_ref: Option<String>,
    pub revision: u64,
    pub last_writer_run: Option<String>,
    pub last_writer_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowStateEntry {
    pub workflow: String,
    pub key: String,
    pub value: Value,
    pub metadata: Option<Value>,
    pub secret: bool,
    pub secret_ref: Option<String>,
    pub revision: u64,
    pub last_writer_run: Option<String>,
    pub last_writer_at_ms: u64,
    pub last_writer_key: String,
}

impl WorkflowStateEntry {
    pub fn view(&self) -> WorkflowStateView {
        WorkflowStateView {
            workflow: self.workflow.clone(),
            key: self.key.clone(),
            value: (!self.secret).then(|| self.value.clone()),
            metadata: self.metadata.clone(),
            secret: self.secret,
            redacted: self.secret,
            secret_ref: self.secret_ref.clone(),
            revision: self.revision,
            last_writer_run: self.last_writer_run.clone(),
            last_writer_at_ms: self.last_writer_at_ms,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowFile {
    pub workflows: Vec<WorkflowDefinition>,
    #[serde(default)]
    pub explicit_triggers: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub revisions: Vec<WorkflowRevision>,
    #[serde(default)]
    pub automations: Vec<WorkflowAutomation>,
    #[serde(default)]
    pub state: Vec<WorkflowStateEntry>,
    #[serde(default)]
    pub state_revisions: BTreeMap<String, u64>,
    #[serde(default)]
    pub state_deletions: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub state_receipts: BTreeMap<String, WorkflowStateView>,
    #[serde(default)]
    pub state_receipt_fingerprints: BTreeMap<String, String>,
    #[serde(default)]
    pub deleted_workflow_revisions: BTreeMap<String, u64>,
    #[serde(default)]
    pub automation_revisions: BTreeMap<String, u64>,
}

pub fn check_state_lifetime(file: &WorkflowFile, workflow: &str, revision: Option<u64>) -> io::Result<()> {
    if let Some(revision) = revision
        && file.deleted_workflow_revisions.get(workflow).is_some_and(|deleted| revision <= *deleted)
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "workflow lifetime changed"));
    }
    Ok(())
}

pub fn validate_state_key(workflow: &str, key: &str) -> io::Result<()> {
    if workflow.is_empty() || workflow.len() > 128 || key.is_empty() || key.len() > 256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid workflow state key",
        ));
    }
    Ok(())
}



#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn state_keys_are_bounded() {
        let long = "x".repeat(257);
        for (workflow, key, ok) in [("w", "k", true), ("", "k", false), ("w", "", false), ("w", long.as_str(), false)] {
            assert_eq!(validate_state_key(workflow, key).is_ok(), ok, "{workflow:?} {key:?}");
        }
    }

    #[test]
    fn secret_state_view_is_redacted() {
        let entry = WorkflowStateEntry {
            workflow: "w".into(), key: "k".into(), value: json!("s3"), metadata: None, secret: true,
            secret_ref: Some("ref".into()), revision: 2, last_writer_run: None, last_writer_at_ms: 1,
            last_writer_key: "wk".into(),
        };
        let view = entry.view();
        assert_eq!((view.value, view.redacted), (None, true));
    }

    #[test]
    fn deleted_workflow_lifetime_is_enforced() {
        let mut file = WorkflowFile::default();
        file.deleted_workflow_revisions.insert("w".into(), 3);
        for (revision, ok) in [(None, true), (Some(4), true), (Some(3), false)] {
            assert_eq!(check_state_lifetime(&file, "w", revision).is_ok(), ok);
        }
    }

    #[test]
    fn empty_file_round_trips_and_rejects_unknown_fields() {
        let file = WorkflowFile::default();
        let text = serde_json::to_string(&file).unwrap();
        assert_eq!(serde_json::from_str::<WorkflowFile>(&text).unwrap(), file);
        assert!(serde_json::from_value::<WorkflowFile>(json!({"workflows":[],"extra":1})).is_err());
    }
}
