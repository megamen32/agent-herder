//! Stale active starts. A chat record keeps `active` and its role reservation until the tick stops
//! the run. The tick reads a record only when a sweep sees its chat tab, and the run's own progress
//! timeout is evaluated only there. When the chat-run job ends outside the tick (a herder restart,
//! a cancel), nothing else writes the record, so its roles stay reserved. This module decides from
//! the job state whether an active start is stale. All functions are pure; the reads and the CAS
//! save are in `tick_edge::clear_stale_active`.
use super::{ChatRecord, tick::PROGRESS_TIMEOUT_S};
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
        RunLookup::Job(JobState::Running | JobState::Waiting) => Liveness::Alive,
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
        .map(|run| now_s.saturating_sub(run.state.last_progress_at))
}

/// Pure: the record after its stale active start is cleared. The queue stays, so the next tick starts
/// the next queued start. Pending steps of the dead run are dropped with it, since no later step
/// would ever settle them and they would keep the record from reserving roles again.
pub fn cleared(chat: &ChatRecord) -> ChatRecord {
    let mut next = chat.clone();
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
            (RunLookup::Job(JobState::Interrupted), Some(0), false),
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
            (RunLookup::Job(JobState::Interrupted), Liveness::Unknown),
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
                progress: None,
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
            preceding: vec![],
            previous_answer: None,
            blocked_reason: None,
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
        }];
        let next = cleared(&record);
        assert!(next.active.is_none());
        assert!(next.roles.is_none());
        assert!(next.runtime.run.is_none());
        assert!(next.runtime.pending.is_empty());
        assert_eq!(next.queue, record.queue);
        assert_eq!(next.version, record.version + 1);
    }
}
