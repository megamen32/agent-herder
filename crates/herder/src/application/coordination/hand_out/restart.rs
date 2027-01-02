use super::{Answer, Ended};
use crate::error::FAST_AGENT_RESTART_UNAVAILABLE;

/// The first line is the host's terminal error, not the route's diagnostic history.
pub(in crate::application::coordination) fn restart_interruption(answer: &Answer) -> bool {
    answer.outcome == Ended::Lost
        && matches!(
            answer
                .result
                .lines()
                .next()
                .map(|line| line.strip_prefix("Error: ").unwrap_or(line)),
            Some(
                "Interrupted before FastAgent confirmed a native session; task was not replayed"
                    | FAST_AGENT_RESTART_UNAVAILABLE
            )
        )
}

#[test]
fn only_exact_restart_unavailability_is_free() {
    for (outcome, result, expected) in [
        ("lost", FAST_AGENT_RESTART_UNAVAILABLE, true),
        (
            "lost",
            "Interrupted before FastAgent confirmed a native session; task was not replayed",
            true,
        ),
        (
            "lost",
            "FastAgent could not continue the worker after a restart",
            false,
        ),
        ("lost", "CLI died without progress", false),
        (
            "lost",
            "CLI died
FastAgent was interrupted and could not restart the worker",
            false,
        ),
        ("not_done", FAST_AGENT_RESTART_UNAVAILABLE, false),
    ] {
        let answer: Answer =
            serde_json::from_value(serde_json::json!({"outcome":outcome,"result":result})).unwrap();
        assert_eq!(restart_interruption(&answer), expected, "{result}");
    }
}
