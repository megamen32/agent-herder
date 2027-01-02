//! Stale active starts. A chat record keeps `active` and its role reservation until the tick stops
//! the run. When the chat-run job ends outside the tick (for example,
//! a cancel), nothing else writes the record, so its roles stay reserved. This module decides from
//! the job state whether an active start is stale. All functions are pure; the reads and the CAS
//! save are in `tick_edge::clear_stale_active`.
use super::{
    ChatRecord, finish,
    tick::{Effect, Intent, PROGRESS_TIMEOUT_S},
};
use crate::application::automation_jobs::JobState;

/// What the job store says about the run of an active start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunLookup {
    /// The active start has no `run_id`: its admission is not stored yet.
    NoRunId,
    /// The job store could not be read.
    Unread,
    /// No job has the stored run id.
    NotFound,
    /// The job has this state.
    Job(JobState),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Liveness {
    Alive,
    Over,
    Unknown,
}

/// Pure: whether the run is known to be alive or over. `running` and `waiting` are alive; a missing,
/// failed, cancelled or completed job is over. Every other state is unknown.
pub fn liveness(lookup: &RunLookup) -> Liveness {
    match lookup {
        RunLookup::Job(JobState::Running | JobState::Waiting | JobState::Interrupted) => Liveness::Alive,
        RunLookup::NotFound
        | RunLookup::Job(JobState::Failed | JobState::Cancelled | JobState::Completed) => {
            Liveness::Over
        }
        RunLookup::NoRunId | RunLookup::Unread | RunLookup::Job(_) => Liveness::Unknown,
    }
}

/// Pure: whether the active start is stale. An unknown run is stale only after `PROGRESS_TIMEOUT_S`
/// without progress (`idle_s`, None when the record holds no run); a live run never is.
pub fn is_stale(lookup: &RunLookup, idle_s: Option<u64>) -> bool {
    match liveness(lookup) {
        Liveness::Alive => false,
        Liveness::Over => true,
        Liveness::Unknown => idle_s.is_some_and(|idle| idle >= PROGRESS_TIMEOUT_S),
    }
}

/// Pure: seconds since the run last progressed, None when the record holds no run.
pub fn idle_seconds(chat: &ChatRecord, now_s: u64) -> Option<u64> {
    chat.runtime
        .run
        .as_ref()
        .map(|run| if super::text_runs::waiting_on_checks(chat, now_s) {
            0
        } else {
            now_s.saturating_sub(run.state.last_progress_at)
        })
}

/// Pure: the text of the callback that tells the owner a run was interrupted. The last result is cut
/// like the end-of-run callback's; the owner resumes only by writing the command again, a goal with its text.
pub fn interrupted_text(result: &str, goal: Option<&str>, chat: &str) -> String {
    let command = goal.map_or("/autopilot".to_owned(), |goal| format!("/goal {goal}"));
    let shown: String = result.chars().take(finish::RESULT_LIMIT).collect();
    let last = if shown.is_empty() { "нет".to_owned() } else { shown };
    format!(
        "Автопилот: работа прервана (рестарт herder или потерянный запуск), последний результат: {last}; чтобы продолжить, напишите {command}\n\nЧат: {chat}"
    )
}

/// Pure: the callback owed to the run's thread when its stale start is cleared, keyed as the run's
/// end-of-run callback (`<run>:finish`). None for a run without a callback thread, and without a run.
pub fn interrupted_callback(chat: &ChatRecord) -> Option<Intent> {
    let run = chat.runtime.run.as_ref()?;
    let thread = run.callback.clone()?;
    let start = &chat.active.as_ref()?.start;
    let run_key = start.manual_key.clone();
    Some(Intent {
        key: format!("{run_key}:finish"),
        effect: Effect::CallbackFinish {
            run_key,
            thread,
            text: interrupted_text(&run.result, start.goal.as_deref(), &chat.chat),
        },
        receipt: None,
        attempts: 0,
        handed: None,
    })
}

/// Pure: the record after its stale active start is cleared. The queue stays, so the next tick starts
/// the next queued start. Pending steps of the dead run are dropped with it, since no later step
/// would ever settle them and they would keep the record from reserving roles again. The owed
/// callback of the interrupted run, if any, is kept: the owner hears that the work stopped.
pub fn cleared(chat: &ChatRecord) -> ChatRecord {
    let mut next = chat.clone();
    next.runtime.callbacks.extend(interrupted_callback(chat));
    next.active = None;
    next.roles = None;
    next.runtime.run = None;
    next.runtime.pending.clear();
    next.version += 1;
    next
}

#[cfg(test)]
#[path = "stale_active_tests.rs"]
mod shell_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autopilot_stale_active_is_stale_table() {
        let cases = [
            (RunLookup::Job(JobState::Failed), None, true),
            (RunLookup::Job(JobState::Cancelled), None, true),
            (RunLookup::Job(JobState::Completed), None, true),
            (RunLookup::NotFound, None, true),
            (RunLookup::Job(JobState::Running), Some(10_000), false),
            (RunLookup::Job(JobState::Waiting), Some(10_000), false),
            (RunLookup::Job(JobState::Queued), Some(1_799), false),
            (RunLookup::Job(JobState::Queued), Some(1_800), true),
            (RunLookup::Job(JobState::Cancelling), Some(1_800), true),
            (RunLookup::Job(JobState::Interrupted), Some(10_000), false),
            (RunLookup::NoRunId, Some(1_799), false),
            (RunLookup::NoRunId, Some(1_800), true),
            (RunLookup::Unread, Some(1_799), false),
            (RunLookup::Unread, Some(1_800), true),
            (RunLookup::Unread, None, false),
            (RunLookup::NoRunId, None, false),
        ];
        for (lookup, idle, expected) in cases {
            assert_eq!(
                is_stale(&lookup, idle),
                expected,
                "{lookup:?} idle={idle:?}"
            );
        }
    }

    #[test]
    fn autopilot_stale_active_liveness_table() {
        let cases = [
            (RunLookup::Job(JobState::Running), Liveness::Alive),
            (RunLookup::Job(JobState::Waiting), Liveness::Alive),
            (RunLookup::Job(JobState::Failed), Liveness::Over),
            (RunLookup::Job(JobState::Cancelled), Liveness::Over),
            (RunLookup::Job(JobState::Completed), Liveness::Over),
            (RunLookup::NotFound, Liveness::Over),
            (RunLookup::Job(JobState::Queued), Liveness::Unknown),
            (RunLookup::Job(JobState::Cancelling), Liveness::Unknown),
            (RunLookup::Job(JobState::Interrupted), Liveness::Alive),
            (RunLookup::NoRunId, Liveness::Unknown),
            (RunLookup::Unread, Liveness::Unknown),
        ];
        for (lookup, expected) in cases {
            assert_eq!(liveness(&lookup), expected, "{lookup:?}");
        }
    }

    #[test]
    fn autopilot_stale_active_idle_seconds_table() {
        use crate::workflows::autopilot::tick::{Run, Runtime};
        use crate::workflows::autopilot::{ChatRecord, roles::Reservation};
        let mut with_run = ChatRecord::new("p", "c");
        let state = crate::adapters::chatgpt::autopilot_loop::State::new("k".into(), 100);
        with_run.runtime = Runtime {
            run: Some(Run {
                state,
                cursor: String::new(),
                expected_user: None,
                human: vec![],
                goal: None,
                result: String::new(),
                callback: None,
                reservation: Reservation {
                    worker: "w".into(),
                    summarizer: "s".into(),
                    leader: "l".into(),
                },
                progress: None, declared: None, command_ms: None, facts: None,
            }),
            ..Runtime::default()
        };
        let without_run = ChatRecord::new("p", "c");
        assert_eq!(idle_seconds(&with_run, 2_000), Some(1_900));
        assert_eq!(idle_seconds(&with_run, 50), Some(0));
        assert_eq!(idle_seconds(&without_run, 2_000), None);
    }

    #[test]
    fn autopilot_stale_active_cleared_releases_the_run_and_keeps_the_queue() {
        use crate::workflows::autopilot::{
            Active, Start,
            roles::Reservation,
            tick::{Effect, Intent},
        };
        let start = |key: &str| Start {
            command_id: format!("cmd-{key}"),
            manual_key: key.into(),
            hint: None,
            goal: None,
            preceding: vec![],
            previous_answer: None,
            blocked_reason: None,
            moves: 0,
        };
        let mut record = ChatRecord::new("p", "c");
        record.version = 7;
        record.roles = Some(Reservation {
            worker: "w".into(),
            summarizer: "s".into(),
            leader: "l".into(),
        });
        record.active = Some(Active {
            start: start("run-a"),
            off_requested: false,
            run_id: Some("job-1".into()),
        });
        record.queue = vec![start("run-b")];
        record.runtime.pending = vec![Intent {
            key: "run-a:stop".into(),
            effect: Effect::StopRun {
                run_key: "run-a".into(),
                reason: "x".into(),
            },
            receipt: None,
            attempts: 0,
            handed: None,
        }];
        let next = cleared(&record);
        assert!(next.active.is_none());
        assert!(next.roles.is_none());
        assert!(next.runtime.run.is_none());
        assert!(next.runtime.pending.is_empty());
        assert_eq!(next.queue, record.queue);
        assert_eq!(next.version, record.version + 1);
    }

    #[test]
    fn autopilot_stale_active_interrupted_text_table() {
        let long = "я".repeat(finish::RESULT_LIMIT + 10);
        let cut = "я".repeat(finish::RESULT_LIMIT);
        let cases = [
            (
                "ШАГ 1 ГОТОВ",
                "c",
                "Автопилот: работа прервана (рестарт herder или потерянный запуск), последний результат: ШАГ 1 ГОТОВ; чтобы продолжить, напишите /autopilot\n\nЧат: c".to_owned(),
            ),
            (
                "",
                "c",
                "Автопилот: работа прервана (рестарт herder или потерянный запуск), последний результат: нет; чтобы продолжить, напишите /autopilot\n\nЧат: c".to_owned(),
            ),
            (
                long.as_str(),
                "c",
                format!("Автопилот: работа прервана (рестарт herder или потерянный запуск), последний результат: {cut}; чтобы продолжить, напишите /autopilot\n\nЧат: c"),
            ),
        ];
        for (result, chat, expected) in cases {
            assert_eq!(interrupted_text(result, None, chat), expected, "{result:?}");
        }
        assert!(interrupted_text("", Some("ship it"), "c").contains("напишите /goal ship it\n"));
    }

    #[test]
    fn autopilot_stale_active_interrupted_callback_table() {
        use crate::workflows::autopilot::{
            Active, Start,
            roles::Reservation,
            tick::{Effect, Run, Runtime},
        };
        use crate::adapters::chatgpt::autopilot_loop::State;
        let run = |callback: Option<&str>| Run {
            state: State::new("autopilot:k".into(), 0),
            cursor: String::new(),
            expected_user: None,
            human: vec![],
            goal: None,
            result: "last".into(),
            callback: callback.map(str::to_owned),
            reservation: Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() },
            progress: None, declared: None, command_ms: None, facts: None,
        };
        let chat = |run: Option<Run>, active: bool| {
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
                record.active = Some(Active { start, off_requested: false, run_id: Some("job-1".into()) });
            }
            record.runtime = Runtime { run, ..Runtime::default() };
            record
        };
        let owed = Intent {
            key: "autopilot:k:finish".into(),
            effect: Effect::CallbackFinish {
                run_key: "autopilot:k".into(),
                thread: "thread-1".into(),
                text: interrupted_text("last", None, "chat-1"),
            },
            receipt: None,
            attempts: 0,
            handed: None,
        };
        assert_eq!(interrupted_callback(&chat(Some(run(Some("thread-1"))), true)), Some(owed));
        assert_eq!(interrupted_callback(&chat(Some(run(None)), true)), None, "no thread, no callback");
        assert_eq!(interrupted_callback(&chat(None, true)), None, "no run, no callback");
        assert_eq!(interrupted_callback(&chat(Some(run(Some("thread-1"))), false)), None, "no active start");
    }

    #[test]
    fn autopilot_stale_active_cleared_keeps_the_interrupted_callback() {
        use crate::workflows::autopilot::{
            Active, Start,
            roles::Reservation,
            tick::{Run, Runtime},
        };
        use crate::adapters::chatgpt::autopilot_loop::State;
        let mut record = ChatRecord::new("maha", "chat-1");
        record.active = Some(Active {
            start: Start {
                command_id: "cmd".into(),
                manual_key: "autopilot:k".into(),
                hint: None,
                goal: None,
                preceding: vec![],
                previous_answer: None,
                blocked_reason: None,
                moves: 0,
            },
            off_requested: false,
            run_id: Some("job-1".into()),
        });
        record.runtime = Runtime {
            run: Some(Run {
                state: State::new("autopilot:k".into(), 0),
                cursor: String::new(),
                expected_user: None,
                human: vec![],
                goal: None,
                result: "last".into(),
                callback: Some("thread-1".into()),
                reservation: Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() },
                progress: None, declared: None, command_ms: None, facts: None,
            }),
            ..Runtime::default()
        };
        let next = cleared(&record);
        assert!(next.runtime.run.is_none() && next.active.is_none());
        assert_eq!(next.runtime.callbacks, interrupted_callback(&record).into_iter().collect::<Vec<_>>());
        assert_eq!(next.runtime.callbacks.len(), 1);
    }
}
