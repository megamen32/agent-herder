//! Pure rules that keep a parent's callback to the final answer of a session
//! that continues on its own. The watchdog marks an input settled once it will
//! not send «продолжай» after it; until then its finished turn is held back.
use super::{Ask, Plan};

/// A held turn is reported anyway after this long, so a watchdog that never
/// decides delays a callback but never loses it.
pub const HOLD_GRACE_MS: u64 = 5 * 60 * 1000;

/// Whether the watchdog is done with the answer to this input. `fresh` is
/// whether it watched the input arrive: an old turn it never watched is not
/// continued, so it is settled too.
pub fn settles(plan: Plan, fresh: bool) -> bool {
    match plan {
        Plan::Stop | Plan::Ask(_) => true,
        Plan::Wait => !fresh,
        Plan::Continue => false,
    }
}

/// What a parent is told along with the last answer when the watchdog stopped
/// continuing without a completion report.
pub fn note(reason: Ask) -> &'static str {
    match reason {
        Ask::Question => "Автопродолжение остановлено: ChatGPT задал вопрос, ответьте ему.",
        Ask::Stalled => {
            "Автопродолжение остановлено: три хода подряд без продвижения после «продолжай»."
        }
        Ask::Exhausted => {
            "Автопродолжение остановлено: достигнут предел автопродолжений, готовность не сообщена."
        }
    }
}

/// How long a parent may take to take a question over before a person is asked.
pub const PARENT_WAIT_SECS: u64 = 15 * 60;

/// A parent was left to answer, but its callback failed or never appeared:
/// fail open and ask a person. `state` is the stored callback state, if any.
pub fn parent_missed(state: Option<&str>, waited_secs: u64) -> bool {
    match state {
        Some("failed") => true,
        Some(_) => false,
        None => waited_secs >= PARENT_WAIT_SECS,
    }
}

/// The question for a person when the parent did not get it; whole characters only.
pub fn escalation(note: &str, answer: &str) -> String {
    let mut end = answer.len().min(3000);
    while !answer.is_char_boundary(end) {
        end -= 1;
    }
    format!(
        "{note} Родителю сообщить не удалось. Последнее сообщение:\n{}",
        &answer[..end]
    )
}

/// What the parent notifier knows about a child at scan time.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Gate {
    /// The watchdog continues this child on its own.
    pub applies: bool,
    /// The newest input delivered to the child.
    pub latest: Option<String>,
    /// The newest input the watchdog settled.
    pub settled: Option<String>,
    pub note: Option<String>,
}

/// Hold a finished turn while the watchdog may still continue after it. A
/// failed or stopped turn is never held: the parent must hear it at once.
/// `held_ms` is how long this input has been held already.
pub fn holds(gate: &Gate, completed: bool, held_ms: u64) -> bool {
    gate.applies
        && completed
        && gate.latest.is_some()
        && gate.latest != gate.settled
        && held_ms < HOLD_GRACE_MS
}

/// The note to append to a reported turn: only for the settled input itself.
pub fn suffix(gate: &Gate) -> Option<&str> {
    gate.note
        .as_deref()
        .filter(|_| gate.applies && gate.latest.is_some() && gate.latest == gate.settled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settles_table() {
        for (plan, fresh, expected) in [
            (Plan::Stop, true, true),
            (Plan::Stop, false, true),
            (Plan::Ask(Ask::Question), true, true),
            (Plan::Ask(Ask::Stalled), true, true),
            (Plan::Ask(Ask::Exhausted), false, true),
            (Plan::Wait, false, true),
            (Plan::Wait, true, false),
            (Plan::Continue, true, false),
        ] {
            assert_eq!(settles(plan, fresh), expected, "{plan:?} fresh={fresh}");
        }
    }

    #[test]
    fn holds_table() {
        let gate = |applies: bool, latest: Option<&str>, settled: Option<&str>| Gate {
            applies,
            latest: latest.map(Into::into),
            settled: settled.map(Into::into),
            note: None,
        };
        for (g, completed, held, expected) in [
            (gate(true, Some("b"), Some("a")), true, 0, true),
            (gate(true, Some("b"), None), true, 1_000, true),
            (gate(true, Some("b"), Some("b")), true, 0, false),
            (gate(false, Some("b"), Some("a")), true, 0, false),
            (gate(true, Some("b"), Some("a")), false, 0, false),
            (gate(true, None, None), true, 0, false),
            (gate(true, Some("b"), Some("a")), true, HOLD_GRACE_MS - 1, true),
            (gate(true, Some("b"), Some("a")), true, HOLD_GRACE_MS, false),
        ] {
            assert_eq!(holds(&g, completed, held), expected, "{g:?} {completed} {held}");
        }
    }

    #[test]
    fn parent_missed_table() {
        for (state, waited, expected) in [
            (Some("failed"), 0, true),
            (Some("acked"), PARENT_WAIT_SECS * 2, false),
            (Some("queued"), PARENT_WAIT_SECS * 2, false),
            (Some("retrying"), PARENT_WAIT_SECS * 2, false),
            (None, PARENT_WAIT_SECS - 1, false),
            (None, PARENT_WAIT_SECS, true),
        ] {
            assert_eq!(parent_missed(state, waited), expected, "{state:?} {waited}");
        }
    }

    #[test]
    fn escalation_keeps_whole_characters() {
        let text = escalation("N.", &"я".repeat(2000));
        assert!(text.starts_with("N. Родителю сообщить не удалось."));
        assert_eq!(text.split('\n').nth(1).unwrap().chars().count(), 1500);
    }

    #[test]
    fn suffix_only_for_the_settled_input() {
        let text = Some("n".to_string());
        let gate = |latest: &str, settled: &str, applies: bool| Gate {
            applies,
            latest: Some(latest.into()),
            settled: Some(settled.into()),
            note: text.clone(),
        };
        assert_eq!(suffix(&gate("a", "a", true)), Some("n"));
        assert_eq!(suffix(&gate("b", "a", true)), None);
        assert_eq!(suffix(&gate("a", "a", false)), None);
        assert_eq!(suffix(&Gate::default()), None);
        for reason in [Ask::Question, Ask::Stalled, Ask::Exhausted] {
            assert!(note(reason).starts_with("Автопродолжение остановлено"));
        }
    }
}
