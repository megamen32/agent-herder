//! Rust-backed normalization for the shipped Claude daily-analysis workflow.
use super::*;
use serde::Serialize;
use std::collections::BTreeSet;

const NAME: &str = "claude-daily-analysis";
const OWNER: &str = "opencode-noticeplace-local";
const NORMALIZE: &str = "claude_daily_analysis_normalize";
const SOURCE: &str = include_str!("../../workflows/claude-daily-analysis.ts");
const MAX_TASKS: usize = 3;
const MAX_ID_CHARS: usize = 40;
const DEFAULT_CHECK: &str = "State what works or is broken with facts from the snapshot.";

#[derive(Debug, Serialize, PartialEq, Eq)]
pub(super) struct Task {
    id: String,
    task: String,
    check: String,
}

pub(super) fn handles(tool: &str) -> bool {
    tool == NORMALIZE
}

fn bounded_text(value: &str, max_chars: usize) -> String {
    value.chars().take(max_chars).collect()
}

fn unique_id(raw: Option<&str>, ordinal: usize, seen: &mut BTreeSet<String>) -> String {
    let base = raw
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| bounded_text(value, MAX_ID_CHARS))
        .unwrap_or_else(|| format!("task-{ordinal}"));
    if seen.insert(base.clone()) {
        return base;
    }

    // A generated suffix can itself collide with a later planner ID (for example
    // "a", "a-3", "a"). Try candidates until the emitted ID is actually unused.
    let mut suffix_number = ordinal;
    loop {
        let suffix = format!("-{suffix_number}");
        let prefix = bounded_text(&base, MAX_ID_CHARS.saturating_sub(suffix.chars().count()));
        let candidate = format!("{prefix}{suffix}");
        if seen.insert(candidate.clone()) {
            return candidate;
        }
        suffix_number += 1;
    }
}

pub(super) fn normalize_tasks(raw: &Value) -> Vec<Task> {
    let Some(rows) = raw.get("tasks").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut tasks = Vec::new();
    for row in rows {
        if tasks.len() >= MAX_TASKS {
            break;
        }
        let task = row
            .get("task")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| bounded_text(value, 1200))
            .unwrap_or_default();
        if task.is_empty() {
            continue;
        }
        let check = row
            .get("check")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(|value| bounded_text(value, 600))
            .unwrap_or_else(|| DEFAULT_CHECK.to_owned());
        let id = unique_id(
            row.get("id").and_then(Value::as_str),
            tasks.len() + 1,
            &mut seen,
        );
        tasks.push(Task { id, task, check });
    }
    tasks
}

impl WorkflowApplication {
    pub(super) async fn normalize_daily_analysis(
        &self,
        run_id: &str,
        args: Value,
    ) -> Result<Value, String> {
        let (workflow, revision) = self.workflow_identity_for_run(run_id)?;
        let shipped = self
            .workflows
            .get(NAME)
            .map_err(|error| error.to_string())?
            .is_some_and(|saved| saved.revision == revision && saved.source == SOURCE);
        if self.owner_instance() != Some(OWNER) || workflow != NAME || revision == 0 || !shipped {
            return Err(
                "daily-analysis normalization is reserved to the shipped workflow on its owner"
                    .into(),
            );
        }
        serde_json::to_value(normalize_tasks(&args)).map_err(|error| error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn normalization_retries_suffixes_until_the_id_is_unique() {
        let tasks = normalize_tasks(&json!({"tasks": [
            {"id": "a", "task": "first", "check": "facts"},
            {"id": "a-3", "task": "second", "check": "facts"},
            {"id": "a", "task": "third", "check": "facts"}
        ]}));

        assert_eq!(
            tasks
                .iter()
                .map(|task| task.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "a-3", "a-4"]
        );
        let unique = tasks.iter().map(|task| &task.id).collect::<BTreeSet<_>>();
        assert_eq!(unique.len(), tasks.len());
    }

    #[test]
    fn normalization_keeps_tasks_bounded_and_skips_empty_tasks() {
        let rows = (1..=5)
            .map(|index| json!({"id": format!("id-{index}"), "task": "  useful check  "}))
            .chain(std::iter::once(json!({"id": "empty", "task": "  "})))
            .collect::<Vec<_>>();
        let tasks = normalize_tasks(&json!({"tasks": rows}));

        assert_eq!(tasks.len(), MAX_TASKS);
        assert!(tasks.iter().all(|task| task.task == "useful check"));
        assert!(tasks.iter().all(|task| task.check == DEFAULT_CHECK));
    }
}
