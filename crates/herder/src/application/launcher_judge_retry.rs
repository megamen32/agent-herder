use super::{Failure, Task};
use std::time::Duration;

pub(super) enum Event {
    Cancelled,
    Deadline,
    BeforeAttempt { expired: bool },
    Failed { error: Failure, remaining: Duration },
}

#[derive(Debug, PartialEq)]
pub(super) enum Decision {
    Continue,
    Retry(Duration),
    Stop(Failure),
}

pub(super) fn decide(event: Event, task: Task<'_>, attempt: u8, delay: Duration) -> Decision {
    match event {
        Event::Cancelled => Decision::Stop(Failure::Cancelled),
        Event::Deadline => Decision::Stop(Failure::Deadline),
        Event::BeforeAttempt { expired: true } => Decision::Stop(Failure::Deadline),
        Event::BeforeAttempt { expired: false } => Decision::Continue,
        Event::Failed { error: Failure::Transient, remaining }
            if matches!(task, Task::Plan(_)) && attempt == 0 && remaining > delay => Decision::Retry(delay),
        Event::Failed { error, .. } => Decision::Stop(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_cover_retry_deadline_and_failures() {
        let delay = Duration::from_nanos(1);
        let cases = [
            (Event::Cancelled, Task::Plan(&[]), 0, Decision::Stop(Failure::Cancelled)),
            (Event::Deadline, Task::Plan(&[]), 0, Decision::Stop(Failure::Deadline)),
            (Event::BeforeAttempt { expired: false }, Task::Plan(&[]), 0, Decision::Continue),
            (Event::BeforeAttempt { expired: true }, Task::Plan(&[]), 0, Decision::Stop(Failure::Deadline)),
            (Event::Failed { error: Failure::Transient, remaining: Duration::from_nanos(2) }, Task::Plan(&[]), 0, Decision::Retry(delay)),
            (Event::Failed { error: Failure::Transient, remaining: delay }, Task::Plan(&[]), 0, Decision::Stop(Failure::Transient)),
            (Event::Failed { error: Failure::Transient, remaining: Duration::ZERO }, Task::Plan(&[]), 0, Decision::Stop(Failure::Transient)),
            (Event::Failed { error: Failure::Transient, remaining: Duration::from_nanos(2) }, Task::Plan(&[]), 1, Decision::Stop(Failure::Transient)),
            (Event::Failed { error: Failure::Transient, remaining: Duration::from_nanos(2) }, Task::Completion, 0, Decision::Stop(Failure::Transient)),
            (Event::Failed { error: Failure::Transient, remaining: Duration::from_nanos(2) }, Task::Reconcile(&[]), 0, Decision::Stop(Failure::Transient)),
            (Event::Failed { error: Failure::Invalid, remaining: Duration::from_nanos(2) }, Task::Plan(&[]), 0, Decision::Stop(Failure::Invalid)),
            (Event::Failed { error: Failure::Quota, remaining: Duration::from_nanos(2) }, Task::Plan(&[]), 0, Decision::Stop(Failure::Quota)),
            (Event::Failed { error: Failure::Rejected, remaining: Duration::from_nanos(2) }, Task::Plan(&[]), 0, Decision::Stop(Failure::Rejected)),
            (Event::Failed { error: Failure::Cancelled, remaining: Duration::from_nanos(2) }, Task::Plan(&[]), 0, Decision::Stop(Failure::Cancelled)),
            (Event::Failed { error: Failure::Deadline, remaining: Duration::from_nanos(2) }, Task::Plan(&[]), 0, Decision::Stop(Failure::Deadline)),
        ];
        for (event, task, attempt, expected) in cases {
            assert_eq!(decide(event, task, attempt, delay), expected);
        }
    }
}
