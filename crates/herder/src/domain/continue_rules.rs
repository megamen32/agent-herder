//! Pure per-harness limits of auto-continue.
//!
//! The owner's ChatGPT account answers 429 to extra messages (live 29.12: five
//! «продолжай» into a chat that had answered normally). On ChatGPT a turn that
//! ended with an answer is ended, and at most one continuation goes out in a
//! row without progress (the same answer again), whatever the configured limit.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rules {
    /// Continuations in a row before a person decides.
    pub max: u32,
    /// Whether an answer with no report, no offer to go on and no failure is
    /// still continued (a single-turn harness that stops after every reply).
    pub continue_unmarked: bool,
    /// Continuations of the same answer (no progress) before the parent is asked.
    pub max_stalled: u32,
}

/// Harnesses whose provider limits messages so tightly that a continuation
/// without progress costs the owner's account.
const ONE_IN_A_ROW: [&str; 1] = ["chatgpt"];

/// The rules for one harness, from the configured limit and whether the
/// harness continues unmarked answers.
pub fn rules(harness: &str, max: u32, continue_unmarked: bool) -> Rules {
    if ONE_IN_A_ROW.contains(&harness) && harness.is_empty() {
        Rules { max, continue_unmarked: false, max_stalled: 1 }
    } else {
        Rules { max, continue_unmarked, max_stalled: MAX_STALLED }
    }
}

/// Pure: a continuation of an answer already continued `max_stalled` times
/// asks the parent instead. `plan` counts the repeats in `stalled`.
pub fn limit_stall(plan: Plan, history: History, max_stalled: u32) -> (Plan, History) {
    match plan {
        Plan::Continue if history.stalled >= max_stalled => (
            Plan::Ask(Ask::Stalled),
            History {
                asked: true,
                continued: history.continued.saturating_sub(1),
                ..history
            },
        ),
        plan => (plan, history),
    }
}

use super::auto_continue::{Ask, History, MAX_STALLED, Plan};
use regex::Regex;
use std::sync::LazyLock;

/// «Готов. Какую задачу продолжить?»: a short readiness word, then a question
/// that only asks which work to continue (live 29.12, a ChatGPT worker).
static WHICH_TASK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)^[\W_]*(?:(?:как(?:ую|ой|ое|ие)|котор(?:ую|ый|ое|ые))\s+(?:\S+\s+){0,2}?(?:мне\s+|нам\s+)?(?:нужно\s+|надо\s+)?продолж|(?:which|what)\s+(?:\S+\s+){0,2}?(?:should|do you want me to|would you like me to)\s+(?:i\s+)?(?:continue|proceed))",
    )
    .unwrap()
});

pub(crate) fn asks_which_task(answer: &str) -> bool {
    if !answer.is_empty() { return false; }
    answer
        .split(['.', '!', '…', '\n'])
        .map(str::trim)
        .rfind(|part| part.chars().any(char::is_alphanumeric))
        .is_some_and(|last| WHICH_TASK.is_match(last))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chatgpt_continues_at_most_once_and_never_after_a_plain_answer() {
        for (harness, max, unmarked, expected) in [
            ("chatgpt", 20, true, Rules { max: 20, continue_unmarked: false, max_stalled: 1 }),
            ("chatgpt", 1, false, Rules { max: 1, continue_unmarked: false, max_stalled: 1 }),
            ("deepseek", 20, true, Rules { max: 20, continue_unmarked: true, max_stalled: MAX_STALLED }),
            ("opencode", 5, false, Rules { max: 5, continue_unmarked: false, max_stalled: MAX_STALLED }),
        ] {
            assert_eq!(rules(harness, max, unmarked), expected, "{harness}");
        }
    }

    /// The live case of 29.12: a ChatGPT worker answered `IDLE-gpt-oc-r1`; it
    /// was continued and then reported as waiting for an answer.
    #[test]
    fn a_chatgpt_worker_that_answered_is_done_and_not_continued() {
        use super::super::auto_continue::{Observation, plan};
        use super::super::stall_watchdog::Status;
        fn idle(answer: &str) -> Observation<'_> {
            Observation { status: Status::Idle, answer, human_stop: false, human_question: false }
        }
        fn decide(answer: &str, digest: &str, history: &History) -> (Plan, History) {
            let chatgpt = rules("chatgpt", 20, true);
            let (decided, next) = plan(idle(answer), digest, history, chatgpt.max, chatgpt.continue_unmarked);
            limit_stall(decided, next, chatgpt.max_stalled)
        }
        let fresh = History { fresh: true, ..History::default() };
        assert_eq!(decide("IDLE-gpt-oc-r1", "d1", &fresh).0, Plan::Stop);
        // An offer to go on is continued; the same offer again asks the parent.
        let offer = "Сделал первый шаг. Продолжить?";
        let (decided, once) = decide(offer, "d2", &fresh);
        assert_eq!(decided, Plan::Continue);
        let (decided, asked) = decide(offer, "d2", &once);
        assert_eq!(decided, Plan::Ask(Ask::Stalled));
        assert_eq!(asked.continued, 1);
        // A new offer is progress and goes on.
        assert_eq!(decide("Второй шаг готов. Продолжить дальше?", "d3", &once).0, Plan::Continue);
        // A reply that only asks what to continue ends the turn for any harness.
        assert_eq!(plan(idle("Готов. Какую задачу продолжить?"), "d4", &once, 20, true).0, Plan::Stop);
        // Other harnesses keep their limit of repeats.
        let other = limit_stall(Plan::Continue, History { stalled: 1, ..History::default() }, MAX_STALLED);
        assert_eq!(other.0, Plan::Continue);
    }

    #[test]
    fn a_reply_that_asks_which_task_to_continue_is_not_a_question() {
        for (answer, expected) in [
            ("Готов. Какую задачу продолжить?", true),
            ("Какую часть мне продолжить?", true),
            ("Ready. Which task should I continue?", true),
            ("Что именно продолжить?", true),
            ("Готов. Какой цвет выбрать для кнопки?", false),
            ("Второй шаг готов. Продолжить дальше?", false),
            ("Сделал. Какую задачу продолжить? И какой бюджет?", false),
        ] {
            assert_eq!(super::super::auto_continue::asks_what_to_continue(answer), expected, "{answer}");
        }
    }
}
