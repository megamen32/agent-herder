use super::{Answer, Ended};

/// Only the terminal diagnostic from the last place counts, not one in
/// earlier route history (or text returned as a worker's answer).
pub(in crate::application::coordination) fn restart_interruption(answer: &Answer) -> bool {
    use crate::adapters::fast_agent::{LEGACY_RESTART_REQUEUE, RESTART_REQUEUE};
    let first = answer.result.lines().next().unwrap_or_default();
    answer.outcome == Ended::Lost
        && matches!(
            first.strip_prefix("Error: ").unwrap_or(first),
            RESTART_REQUEUE | LEGACY_RESTART_REQUEUE
        )
}

#[cfg(test)]
mod tests {
    use super::super::change;
    use super::*;
    use crate::application::coordination::channel::{fold, GoalState};

    #[test]
    fn only_a_confirmed_fast_agent_interruption_reopens_without_a_try() {
        use crate::adapters::fast_agent::{LEGACY_RESTART_REQUEUE, RESTART_REQUEUE};
        let tasks =
            fold(r#"{"type":"task","id":"a","from":"lead","text":"do a","size":"L","tries":2}"#);
        for (outcome, result, reopened) in [
            (
                Ended::Lost,
                format!("Error: {RESTART_REQUEUE}\nPlaces tried:\n- fixture"),
                true,
            ),
            (Ended::Lost, LEGACY_RESTART_REQUEUE.into(), true),
            (
                Ended::Lost,
                format!("Error: the next place failed\n- {RESTART_REQUEUE}"),
                false,
            ),
            (Ended::NotDone, RESTART_REQUEUE.into(), false),
        ] {
            let answer = Answer {
                outcome,
                result,
                again: 0,
                gpt_refused: false,
                until: None,
            };
            let change = change(&tasks.tasks["a"], &answer, 0);
            assert_eq!(change.tries, if reopened { None } else { Some(3) });
            assert_eq!(
                change.state,
                if reopened {
                    GoalState::Open
                } else {
                    GoalState::Blocked
                }
            );
            assert_eq!(change.due.as_deref(), reopened.then_some(""));
        }
    }
}
