//! Provider admission/terminal failures say nothing about the item.
use super::{Answer, Ended};
use workflows_core::provider_error::{classify, AskError};

pub(super) fn ended(answer: &Answer) -> bool {
    answer.outcome == Ended::Quota
        || (answer.outcome == Ended::Lost
            && answer.result.lines().next().is_some_and(|error| {
                classify(error.strip_prefix("Error: ").unwrap_or(error)) == AskError::Quota
            }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::coordination::{
        channel::{GoalState, Task},
        hand_out::change,
    };

    #[test]
    fn glm_max_without_quota_is_not_the_third_failed_attempt_on_2098() {
        let task = Task {
            tries: 2,
            ..Task::default()
        };
        let answer = |outcome, result: &str| Answer {
            outcome,
            result: result.into(),
            again: 0,
            gpt_refused: false,
            until: None,
        };
        let quota = answer(Ended::Lost,
            "Error: {\"cause\":\"quota_exhausted\",\"httpStatus\":429}\nPlaces tried:\n- glm-max/glm-5.3-flash: quota_exhausted");
        assert!(ended(&quota));
        let got = change(&task, &quota, 0);
        assert_eq!((got.state, got.tries), (GoalState::Open, None));
        assert_eq!(got.due.as_deref(), Some("1970-01-01T00:15:00.000Z"));
        for result in [
            "Error: failed",
            "Error: interrupted\nPlaces tried:\n- previous-model: quota exhausted",
        ] {
            let other = answer(Ended::Lost, result);
            assert!(!ended(&other));
            assert_eq!(change(&task, &other, 0).tries, Some(3));
        }
    }
}
