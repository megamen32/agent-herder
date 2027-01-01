//! A read that meets a momentarily full owner (`node_busy` and friends) is
//! retried briefly instead of failing the whole page ("Не удалось открыть
//! рабочие процессы"). Writes are never retried: their outcome may be unknown.

/// Delays before the second and third attempt of a read.
pub(crate) const READ_RETRY_DELAYS_MS: [u64; 2] = [250, 1000];

/// Tools that only read; repeating them has no effect on the owner.
fn read_only(tool: &str) -> bool {
    tool == "session_list"
        || tool == "session_messages"
        || tool == "session_resolve"
        || tool == "deliver_receipt"
        || tool == "permission_get"
        || tool == "session_queue_get"
        || tool.starts_with("discover_")
        || matches!(
            tool,
            "workflow_list"
                | "workflow_get"
                | "workflow_status"
                | "workflow_revisions"
                | "workflow_runs"
                | "workflow_automations"
                | "workflow_graph"
                | "workflow_state_list"
                | "workflow_artifact"
                | "job_list"
                | "job_get"
        )
}

/// Codes that mean "the owner is full right now", not a verdict on the request.
pub(crate) fn transient(code: &str) -> bool {
    matches!(
        code,
        "node_busy"
            | "owner_busy"
            | "owner_queue_full"
            | "owner_queue_timeout"
            | "scope_busy"
            | "registry_busy"
    )
}

/// Whether attempt `attempt` (0-based) of `tool` that failed with `code` is retried.
pub(crate) fn retry_read(tool: &str, code: &str, attempt: usize) -> bool {
    attempt < READ_RETRY_DELAYS_MS.len() && read_only(tool) && transient(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_reads_that_met_a_busy_owner_are_retried_twice() {
        let cases = [
            ("workflow_runs", "node_busy", 0, true),
            ("workflow_runs", "node_busy", 1, true),
            ("workflow_runs", "node_busy", 2, false),
            ("discover_models", "owner_busy", 0, true),
            ("session_list", "owner_queue_timeout", 0, true),
            ("session_messages", "registry_busy", 0, true),
            ("session_resolve", "registry_busy", 1, true),
            ("session_set_workspace", "registry_busy", 0, false),
            ("workflow_run", "node_busy", 0, false),
            ("deliver_message", "node_busy", 0, false),
            ("session_stop", "owner_busy", 0, false),
            ("workflow_runs", "unauthorized", 0, false),
            ("workflow_runs", "outcome_unknown", 0, false),
        ];
        for (tool, code, attempt, expected) in cases {
            assert_eq!(
                retry_read(tool, code, attempt),
                expected,
                "{tool} {code} {attempt}"
            );
        }
    }
}
