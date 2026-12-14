use super::*;
#[cfg(test)]
#[path = "state_tests.rs"]
mod tests;

pub(super) fn validate_state_key(workflow: &str, key: &str) -> io::Result<()> {
    if workflow.is_empty() || workflow.len() > 128 || key.is_empty() || key.len() > 256 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid workflow state key",
        ));
    }
    Ok(())
}


pub(super) fn apply_state_write(
        file: &mut WorkflowFile, workflow: &str, key: &str, value: Value, secret: bool,
        metadata: Option<Value>, expected_revision: Option<u64>, last_writer_run: Option<&str>,
        writer_key: &str, definition_revision: Option<u64>, record_receipt: bool, now: u64,
    ) -> io::Result<(WorkflowStateView, bool)> {
        validate_state_key(workflow, key)?;
        if let Some(origin) = metadata.as_ref().and_then(|metadata| metadata.get("httpOrigin")) {
            let valid = origin.as_str().and_then(|text| reqwest::Url::parse(text).ok().map(|url| (text, url)))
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
            return Ok((result.clone(), false));
        }
        if key.starts_with("__http_cookie/") {
            let revision = metadata.as_ref().and_then(|value| value["definitionRevision"].as_u64());
            if !WorkflowRepository::is_builtin_name(workflow)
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
            return Ok((existing.view(), false));
        }
        let state_identity = serde_json::to_string(&(workflow, key)).map_err(invalid_data)?;
        let last_revision = file.state_revisions.get(&state_identity).copied().unwrap_or(0);
        let current = file
            .state
            .iter_mut()
            .find(|item| item.workflow == workflow && item.key == key);
        let current_revision = current.as_ref().map_or(0, |item| item.revision);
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
        if let Some(current) = current {
            *current = next.clone();
        } else {
            file.state.push(next.clone());
        }
        file.state_revisions.insert(state_identity, next.revision);
        if let Some(fingerprint) = fingerprint {
            file.state_receipt_fingerprints.insert(receipt.clone(), fingerprint);
            file.state_receipts.insert(receipt, next.view());
        }
        Ok((next.view(), true))
    }

