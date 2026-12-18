//! Pure planning of workflow state writes (revision checks, receipts, HTTP grants).

use crate::digest::digest;
use crate::store_model::{WorkflowFile, WorkflowStateEntry, WorkflowStateView, check_state_lifetime, validate_state_key};
use serde_json::Value;
use std::io;

fn invalid_data(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

pub enum StateWritePlan {
    Replay(WorkflowStateView),
    Write { index: Option<usize>, entry: WorkflowStateEntry, identity: String, receipt: Option<(String, String)> },
}
pub fn apply_state_write(
        file: &WorkflowFile, workflow: &str, key: &str, value: Value, secret: bool,
        metadata: Option<Value>, expected_revision: Option<u64>, last_writer_run: Option<&str>,
        writer_key: &str, definition_revision: Option<u64>, record_receipt: bool, now: u64,
        is_builtin: bool,
    ) -> io::Result<StateWritePlan> {
        validate_state_key(workflow, key)?;
        if let Some(origin) = metadata.as_ref().and_then(|metadata| metadata.get("httpOrigin")) {
            let valid = origin.as_str().and_then(|text| url::Url::parse(text).ok().map(|url| (text, url)))
                .is_some_and(|(text, url)| url.scheme() == "https" && url.origin().ascii_serialization() == text);
            if !valid || !secret || value.as_str().is_none_or(|value| value.is_empty()) {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "HTTP grants require a nonempty secret and a canonical HTTPS origin"));
            }
        }
        check_state_lifetime(file, workflow, definition_revision)?;
        let receipt = match file.deleted_workflow_revisions.get(workflow) {
            Some(deleted) => serde_json::to_string(&(workflow, key, writer_key, deleted)),
            None => serde_json::to_string(&(workflow, key, writer_key)),
        }.map_err(invalid_data)?;
        let fingerprint = if record_receipt {
            let payload = serde_json::to_vec(&(&value, secret, &metadata, expected_revision)).map_err(invalid_data)?;
            Some(digest(&payload))
        } else {
            None
        };
        if record_receipt && let Some(result) = file.state_receipts.get(&receipt) {
            if file.state_receipt_fingerprints.get(&receipt) != fingerprint.as_ref() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "workflow state request key payload conflicts with the saved receipt"));
            }
            return Ok(StateWritePlan::Replay(result.clone()));
        }
        if key.starts_with("__http_cookie/") {
            let revision = metadata.as_ref().and_then(|value| value["definitionRevision"].as_u64());
            if !is_builtin
                && !file.workflows.iter().any(|item| item.name == workflow && Some(item.revision) == revision)
            {
                return Err(io::Error::new(io::ErrorKind::NotFound, "workflow definition changed before cookie capture"));
            }
            let entries = file.state.iter().filter(|item| item.workflow == workflow && item.key.starts_with("__http_cookie/"));
            if entries.clone().count() >= 64 && !entries.into_iter().any(|item| item.key == key) {
                return Err(io::Error::other("workflow cookie capacity reached"));
            }
        }
        if !record_receipt && let Some(existing) = file.state.iter().find(|item| {
            item.workflow == workflow && item.key == key && item.last_writer_key == writer_key
        }) {
            return Ok(StateWritePlan::Replay(existing.view()));
        }
        let state_identity = serde_json::to_string(&(workflow, key)).map_err(invalid_data)?;
        let last_revision = file.state_revisions.get(&state_identity).copied().unwrap_or(0);
        let index = file.state.iter().position(|item| item.workflow == workflow && item.key == key);
        let current_revision = index.map_or(0, |index| file.state[index].revision);
        if expected_revision.is_some_and(|expected| expected != current_revision) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow state revision conflict",
            ));
        }
        let secret_ref = secret.then(|| {
            format!(
                "workflow-state:{}",
                digest(format!("{workflow}\0{key}").as_bytes())
            )
        });
        let next = WorkflowStateEntry {
            workflow: workflow.to_owned(),
            key: key.to_owned(),
            value,
            metadata,
            secret,
            secret_ref,
            revision: current_revision.max(last_revision) + 1,
            last_writer_run: last_writer_run.map(str::to_owned),
            last_writer_at_ms: now,
            last_writer_key: writer_key.to_owned(),
        };
        Ok(StateWritePlan::Write { index, entry: next, identity: state_identity, receipt: fingerprint.map(|fingerprint| (receipt, fingerprint)) })
    }

pub fn apply_write_plan(file: &mut WorkflowFile, plan: StateWritePlan) -> (WorkflowStateView, bool) {
    match plan {
        StateWritePlan::Replay(view) => (view, false),
        StateWritePlan::Write { index, entry, identity, receipt } => {
            let view = entry.view();
            file.state_revisions.insert(identity, entry.revision);
            if let Some(index) = index { file.state[index] = entry; } else { file.state.push(entry); }
            if let Some((receipt, fingerprint)) = receipt {
                file.state_receipt_fingerprints.insert(receipt.clone(), fingerprint);
                file.state_receipts.insert(receipt, view.clone());
            }
            (view, true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn state_write_checks_revision_and_replays_receipt_without_clock() {
        let mut file = WorkflowFile::default();
        for (value, revision, writer, now, expected_ok, expected_changed) in [
            (1, Some(0), "first", 123, true, true),
            (1, Some(0), "first", 456, true, false),
            (2, Some(0), "other", 123, false, false),
            (2, Some(1), "other", 123, true, true),
        ] {
            let before = serde_json::to_value(&file).unwrap();
            let result = apply_state_write(&file, "sample", "key", json!(value), false, None, revision, Some("run"), writer, None, true, now, false);
            assert_eq!(serde_json::to_value(&file).unwrap(), before);
            assert_eq!(result.is_ok(), expected_ok);
            if let Ok(plan) = result { let (view, changed) = apply_write_plan(&mut file, plan); assert_eq!(changed, expected_changed); assert_eq!(view.last_writer_at_ms, 123); }
        }
    }

}
