//! Pure: the callback that tells the Claude thread how a run ended. One per run, sent with the run's
//! own key, so a retry of an unconfirmed send carries the same key. A stop by a human sends nothing.
use super::{ChatRecord, tick::Effect};

pub const RESULT_LIMIT: usize = 1500;
pub const HUMAN_STOP: &str = "disabled by human";

/// The text of the end-of-run callback: the head, the last result cut to `RESULT_LIMIT` characters,
/// and the chat id.
pub fn finish_text(reason: &str, result: &str, chat: &str) -> String {
    let head = if reason == "done" {
        "Автопилот: задача готова".to_owned()
    } else {
        format!("Автопилот остановлен: {reason}")
    };
    let shown: String = result.chars().take(RESULT_LIMIT).collect();
    format!("{head}\n\n{shown}\n\nЧат: {chat}")
}

/// Pure: the finish callback of the run that `reason` stops, read from the record before the run
/// is cleared. None for a human stop, for a run that goes on in a new chat, for a run without a callback thread,
/// and without a run.
pub fn effect(chat: &ChatRecord, reason: &str) -> Option<Effect> {
    if reason == HUMAN_STOP || reason == super::new_chat::MOVED {
        return None;
    }
    let run = chat.runtime.run.as_ref()?;
    let thread = run.callback.clone()?;
    let run_key = chat.active.as_ref()?.start.manual_key.clone();
    Some(Effect::CallbackFinish {
        run_key,
        thread,
        text: finish_text(reason, &run.result, &chat.chat),
    })
}

/// Ends the run in this save. The roles stay reserved until the stop receipt.
pub(super) fn stop(chat: &mut ChatRecord, reason: String) -> Vec<Effect> {
    let finish = effect(chat, &reason);
    let run_key = chat.active.take().unwrap().start.manual_key;
    chat.runtime.run = None;
    chat.runtime.pending.clear();
    std::iter::once(Effect::StopRun { run_key, reason }).chain(finish).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::{Active, Start, tick::{Run, Runtime}, roles::Reservation};
    use crate::adapters::chatgpt::autopilot_loop::State;

    #[test]
    fn autopilot_finish_text_table() {
        let long = "я".repeat(RESULT_LIMIT + 10);
        let cut = "я".repeat(RESULT_LIMIT);
        let cases = [
            ("done", "ШАГ 3", "chat-1", "Автопилот: задача готова\n\nШАГ 3\n\nЧат: chat-1"),
            ("correction limit reached", "", "c", "Автопилот остановлен: correction limit reached\n\n\n\nЧат: c"),
            ("done", long.as_str(), "c", &format!("Автопилот: задача готова\n\n{cut}\n\nЧат: c")),
        ];
        for (reason, result, chat, expected) in cases {
            assert_eq!(finish_text(reason, result, chat), expected, "{reason}");
        }
    }

    fn run(callback: Option<&str>, result: &str) -> Run {
        Run {
            state: State::new("autopilot:k".into(), 0),
            cursor: String::new(),
            expected_user: None,
            human: vec![],
            goal: None,
            result: result.into(),
            callback: callback.map(str::to_owned),
            reservation: Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() },
            progress: None, declared: None, command_ms: None, facts: None,
        }
    }

    fn chat(with_run: Option<Run>, active: bool) -> ChatRecord {
        let mut record = ChatRecord::new("maha", "chat-1");
        if active {
            let start = Start {
                command_id: "cmd".into(),
                manual_key: "autopilot:k".into(),
                hint: None,
                goal: None,
                preceding: vec![],
                previous_answer: None,
                blocked_reason: None,
                moves: 0,
            };
            record.active = Some(Active { start, off_requested: false, run_id: None });
        }
        record.runtime = Runtime { run: with_run, ..Runtime::default() };
        record
    }

    #[test]
    fn autopilot_finish_effect_table() {
        let expected = |reason: &str| Effect::CallbackFinish {
            run_key: "autopilot:k".into(),
            thread: "thread-1".into(),
            text: finish_text(reason, "last", "chat-1"),
        };
        let with_thread = chat(Some(run(Some("thread-1"), "last")), true);
        assert_eq!(effect(&with_thread, "done"), Some(expected("done")));
        assert_eq!(effect(&with_thread, "timed out"), Some(expected("timed out")));
        assert_eq!(effect(&with_thread, HUMAN_STOP), None, "a human stop sends nothing");
        assert_eq!(effect(&chat(Some(run(None, "last")), true), "done"), None, "no thread, no callback");
        assert_eq!(effect(&chat(None, true), "turn failed"), None, "no run, no callback");
        assert_eq!(effect(&chat(Some(run(Some("thread-1"), "last")), false), "done"), None, "no active start");
    }
}
