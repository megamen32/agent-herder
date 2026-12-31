pub(super) fn bounded_status(
    needs_permission: bool,
    archived: bool,
    running: bool,
    outcome: Option<&str>,
) -> &'static str {
    if needs_permission {
        "needs_input"
    } else if archived {
        "stopped"
    } else if running {
        "running"
    } else if outcome
        .is_some_and(|value| matches!(value, "failed" | "error" | "cancelled" | "interrupted"))
    {
        "failed"
    } else {
        "idle"
    }
}
