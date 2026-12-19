//! The one place that names the autopilot read waits: the account listing and one chat read. Pure:
//! the values, and the wording of a wait that ran out. The waits themselves are at the edge in
//! `discovery`.
use std::time::Duration;

/// Wait of one chat read, in whole seconds. A chat read is several bridge calls in a row, and the
/// bridge gives a single call 30 s, so the whole read gets more than that.
pub const READ_DEADLINE_SECS: u64 = 60;

/// Wait of one account listing. Never shorter than a chat read.
pub const READ_DEADLINE: Duration = Duration::from_secs(READ_DEADLINE_SECS);
pub const LISTING_DEADLINE: Duration = READ_DEADLINE;

/// Pure: the detail of a wait that ran out, e.g. `read timed out after 60 s`. It is the only text
/// that names a deadline, so a warning can tell a timeout from another transport failure.
pub fn timed_out_text(stage: &str, deadline: Duration) -> String {
    format!("{stage} timed out after {} s", deadline.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::chatgpt::passive::PassiveError;
    use crate::workflows::autopilot::failure_text::describe;

    #[test]
    fn autopilot_read_deadline_is_pinned_and_at_least_thirty_seconds() {
        assert_eq!(READ_DEADLINE, Duration::from_secs(60));
        assert!(READ_DEADLINE >= Duration::from_secs(30));
        assert_eq!(LISTING_DEADLINE, READ_DEADLINE);
    }

    #[test]
    fn autopilot_read_timeout_text_names_the_stage_and_whole_seconds() {
        let cases = [
            ("read", Duration::from_secs(60), "read timed out after 60 s"),
            ("listing", Duration::from_secs(30), "listing timed out after 30 s"),
            ("read", Duration::from_millis(1_500), "read timed out after 1 s"),
        ];
        for (stage, deadline, expected) in cases {
            assert_eq!(timed_out_text(stage, deadline), expected, "stage={stage} deadline={deadline:?}");
        }
    }

    #[test]
    fn autopilot_read_timeout_is_shown_as_a_timeout_not_a_bare_transport_error() {
        let timed_out = describe(&PassiveError::Transport, Some(&timed_out_text("read", READ_DEADLINE)));
        assert_eq!(timed_out, "Transport: read timed out after 60 s");
        assert_eq!(describe(&PassiveError::Transport, None), "Transport");
    }
}
