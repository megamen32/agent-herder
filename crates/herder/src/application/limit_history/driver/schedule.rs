//! Pure scheduler for the event path, normal passes, and the Codex backstop.
use std::{collections::BTreeSet, path::PathBuf, time::Duration};
use tokio::time::Instant;

const NORMAL: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Backstop {
    Bootstrap,
    Reconcile,
}

#[derive(Clone, Copy)]
enum Deadline {
    At(Instant, Backstop),
    AfterSuccess(Instant),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Work {
    pub(super) normal: bool,
    pub(super) backstop: Option<Backstop>,
}

pub(super) enum Completion {
    Committed {
        events: usize,
        only: usize,
    },
    /// A busy lock and a failed pass both leave the events uncommitted.
    Deferred(BTreeSet<PathBuf>),
    /// The task owned the watcher and its event batch. Recover via a backstop.
    WatchLost,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Report {
    Bootstrap {
        files: usize,
        events: usize,
    },
    Reconcile {
        only: usize,
        total: usize,
        events: usize,
    },
}

pub(super) struct Schedule {
    next_normal: Instant,
    deadline: Deadline,
    period: Duration,
    event_files: usize,
    only_files: usize,
    pub(super) retry: BTreeSet<PathBuf>,
}

impl Schedule {
    pub(super) fn new(now: Instant, period: Duration) -> Self {
        Self {
            next_normal: now,
            deadline: Deadline::At(now, Backstop::Bootstrap),
            period,
            event_files: 0,
            only_files: 0,
            retry: BTreeSet::new(),
        }
    }

    fn backstop(&self) -> (Instant, Backstop) {
        match self.deadline {
            Deadline::At(at, kind) => (at, kind),
            Deadline::AfterSuccess(last) => (last + self.period, Backstop::Reconcile),
        }
    }

    pub(super) fn wake_at(&self) -> Instant {
        self.next_normal.min(self.backstop().0)
    }

    pub(super) fn work(&self, now: Instant) -> Work {
        let (at, kind) = self.backstop();
        Work {
            normal: now >= self.next_normal,
            backstop: (now >= at).then_some(kind),
        }
    }

    pub(super) fn complete(
        mut self,
        now: Instant,
        work: Work,
        setting: Option<Duration>,
        completion: Completion,
    ) -> (Self, Option<Report>) {
        if let Some(period) = setting {
            self.period = period;
        }
        if work.normal {
            self.next_normal = now + NORMAL;
        }
        let report = match completion {
            Completion::Committed { events, only } => {
                self.event_files += events;
                work.backstop.map(|kind| {
                    let events = std::mem::take(&mut self.event_files);
                    self.deadline = Deadline::AfterSuccess(now);
                    match kind {
                        Backstop::Bootstrap => Report::Bootstrap {
                            files: only,
                            events,
                        },
                        Backstop::Reconcile => {
                            self.only_files += only;
                            Report::Reconcile {
                                only,
                                total: self.only_files,
                                events,
                            }
                        }
                    }
                })
            }
            Completion::Deferred(events) => {
                self.retry = events;
                if let Some(kind) = work.backstop {
                    self.deadline = Deadline::At(now + NORMAL, kind);
                }
                None
            }
            Completion::WatchLost => {
                self.deadline = Deadline::At(now + NORMAL, self.backstop().1);
                None
            }
        };
        (self, report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bootstrap_then_events_then_reconcile_report_only_their_own_files() {
        let now = Instant::now();
        let period = Duration::from_secs(60);
        let schedule = Schedule::new(now, period);
        assert_eq!(schedule.wake_at(), now);
        let work = schedule.work(now);
        assert_eq!(
            work,
            Work {
                normal: true,
                backstop: Some(Backstop::Bootstrap)
            }
        );
        let (schedule, report) = schedule.complete(
            now,
            work,
            None,
            Completion::Committed {
                events: 3,
                only: 20,
            },
        );
        assert_eq!(
            report,
            Some(Report::Bootstrap {
                files: 20,
                events: 3
            })
        );
        assert_eq!(schedule.wake_at(), now + period);

        let event_at = now + Duration::from_secs(1);
        let work = schedule.work(event_at);
        assert_eq!(
            work,
            Work {
                normal: false,
                backstop: None
            }
        );
        let (schedule, report) = schedule.complete(
            event_at,
            work,
            None,
            Completion::Committed { events: 2, only: 0 },
        );
        assert_eq!(report, None);
        let due = now + period;
        let work = schedule.work(due);
        assert_eq!(
            work,
            Work {
                normal: false,
                backstop: Some(Backstop::Reconcile)
            }
        );
        let (schedule, report) = schedule.complete(
            due,
            work,
            None,
            Completion::Committed { events: 1, only: 1 },
        );
        assert_eq!(
            report,
            Some(Report::Reconcile {
                only: 1,
                total: 1,
                events: 3
            })
        );
        let due = due + period;
        let work = schedule.work(due);
        let (_, report) = schedule.complete(
            due,
            work,
            None,
            Completion::Committed { events: 0, only: 2 },
        );
        assert_eq!(
            report,
            Some(Report::Reconcile {
                only: 2,
                total: 3,
                events: 0
            })
        );
    }

    #[test]
    fn busy_or_failed_pass_requeues_events_and_preserves_bootstrap_on_retry() {
        let now = Instant::now();
        let mut schedule = Schedule::new(now, Duration::from_secs(1800));
        let paths = BTreeSet::from([PathBuf::from("rollout-pending.jsonl")]);
        let work = schedule.work(now);
        let (next, report) =
            schedule.complete(now, work, None, Completion::Deferred(paths.clone()));
        schedule = next;
        assert_eq!(report, None);
        assert_eq!(std::mem::take(&mut schedule.retry), paths);
        assert_eq!(schedule.wake_at(), now + NORMAL);
        let before_retry = now + Duration::from_secs(1);
        let work = schedule.work(before_retry);
        assert_eq!(work.backstop, None);
        let (mut schedule, report) = schedule.complete(
            before_retry,
            work,
            Some(Duration::from_secs(60)),
            Completion::Deferred(paths.clone()),
        );
        assert_eq!(report, None);
        assert_eq!(std::mem::take(&mut schedule.retry), paths);
        assert_eq!(schedule.wake_at(), now + NORMAL);
        assert_eq!(
            schedule.work(now + NORMAL).backstop,
            Some(Backstop::Bootstrap)
        );
    }

    #[test]
    fn a_runtime_period_change_uses_the_last_committed_reconcile_as_anchor() {
        let now = Instant::now();
        let schedule = Schedule::new(now, Duration::from_secs(1800));
        let work = schedule.work(now);
        let (schedule, _) = schedule.complete(
            now,
            work,
            None,
            Completion::Committed { events: 0, only: 0 },
        );
        let due = now + NORMAL;
        let work = schedule.work(due);
        assert_eq!(
            work,
            Work {
                normal: true,
                backstop: None
            }
        );
        let new_period = Duration::from_secs(150);
        let (schedule, report) = schedule.complete(
            due,
            work,
            Some(new_period),
            Completion::Committed { events: 0, only: 0 },
        );
        assert_eq!(report, None);
        assert_eq!(schedule.wake_at(), now + new_period);
        assert_eq!(
            schedule.work(now + new_period).backstop,
            Some(Backstop::Reconcile)
        );
    }

    #[test]
    fn lost_watch_advances_the_backstop_without_reporting_a_commit() {
        let now = Instant::now();
        let schedule = Schedule::new(now, Duration::from_secs(1800));
        let work = schedule.work(now);
        let (schedule, _) = schedule.complete(
            now,
            work,
            None,
            Completion::Committed { events: 0, only: 0 },
        );
        let due = now + NORMAL;
        let work = schedule.work(due);
        assert_eq!(work.backstop, None);
        let (schedule, report) = schedule.complete(due, work, None, Completion::WatchLost);
        assert_eq!(report, None);
        let retry = due + NORMAL;
        assert_eq!(schedule.wake_at(), retry);
        assert_eq!(schedule.work(retry).backstop, Some(Backstop::Reconcile));
    }
}
