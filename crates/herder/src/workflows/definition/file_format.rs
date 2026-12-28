use super::super::*;

pub(in crate::workflows) fn decode(bytes: &[u8]) -> io::Result<(WorkflowFile, bool)> {
    let (mut file, legacy) = match serde_json::from_slice(bytes).map_err(invalid_data)? {
        StoredWorkflows::Current(envelope) => (envelope.herder_workflows_v2, false),
        StoredWorkflows::Legacy(file) => (file, true),
        StoredWorkflows::LegacyTypeScript(rows) => {
            let workflows = rows.into_iter().map(|row| {
                let updated_at_ms = chrono::DateTime::parse_from_rfc3339(&row.updated_at)
                    .map_err(invalid_data)?.timestamp_millis();
                Ok(WorkflowDefinition {
                    name: row.name, source: row.source, triggers: None, revision: 1,
                    updated_at_ms: u64::try_from(updated_at_ms).map_err(invalid_data)?, builtin: false, keep_days: None, used_at_ms: None,
                })
            }).collect::<io::Result<_>>()?;
            (WorkflowFile { workflows, ..WorkflowFile::default() }, true)
        }
    };
    for workflow in &mut file.workflows {
        workflow.revision = workflow.revision.max(1);
        if workflow.triggers.is_none() {
            workflow.triggers = workflow_triggers_from_source(&workflow.source);
        }
    }
    Ok((file, legacy))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_current_and_legacy_formats() {
        for (input, legacy) in [
            (r#"{"workflows":null,"herder_workflows_v2":{"workflows":[]}}"#, false),
            (r#"{"workflows":[]}"#, true),
            (r#"[{"name":"sample","source":"source","updatedAt":"2020-01-01T00:00:00Z"}]"#, true),
        ] {
            let (file, actual_legacy) = decode(input.as_bytes()).unwrap();
            assert_eq!(actual_legacy, legacy);
            assert_eq!(file.workflows.len(), usize::from(input.starts_with('[')));
            if let Some(workflow) = file.workflows.first() {
                assert_eq!(workflow.name, "sample");
                assert_eq!(workflow.revision, 1);
                assert_eq!(workflow.updated_at_ms, 1_577_836_800_000);
            }
        }
        assert!(decode(b"not json").is_err());
        assert!(decode(br#"[{"name":"sample","source":"source","updatedAt":"invalid"}]"#).is_err());
    }
}
