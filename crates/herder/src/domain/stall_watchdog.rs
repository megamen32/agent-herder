//! Pure policy; callers must enforce the same fences again at effect time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Working,
    Idle,
    Done,
    Unknown,
}

#[derive(Clone, Copy, Debug)]
pub struct Snapshot<'a> {
    pub message: Option<&'a str>,
    pub status: Status,
    pub at: u64,
    pub human_question: bool,
    pub human_stop: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Strategy {
    Continue,
    FreshChat,
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub interval: u64,
    pub cooldown: u64,
    pub max_attempts: u32,
    pub strategy: Strategy,
}

#[derive(Clone, Copy, Debug)]
pub struct History {
    pub attempts: u32,
    pub last_restart: Option<u64>,
    pub escalated: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Noop,
    TakeSnapshot,
    StopAndContinue,
    StartFreshChat,
    Escalate,
}

pub fn decide(
    prev: Option<Snapshot<'_>>,
    current: Snapshot<'_>,
    now: u64,
    cfg: Config,
    history: History,
) -> Action {
    if current.status != Status::Working
        || current.human_question
        || current.human_stop
        || current.message.is_none()
        || current.at > now
    {
        return Action::Noop;
    }
    let Some(prev) = prev else {
        return Action::TakeSnapshot;
    };
    if now.saturating_sub(prev.at) < cfg.interval
        || current.at < prev.at.saturating_add(cfg.interval)
    {
        return Action::Noop;
    }
    if prev.status != Status::Working
        || prev.human_question
        || prev.human_stop
        || prev.message != current.message
    {
        return Action::TakeSnapshot;
    }
    if history
        .last_restart
        .is_some_and(|at| now.saturating_sub(at) < cfg.cooldown)
    {
        return Action::Noop;
    }
    if history.attempts >= cfg.max_attempts {
        return if history.escalated {
            Action::Noop
        } else {
            Action::Escalate
        };
    }
    match cfg.strategy {
        Strategy::Continue => Action::StopAndContinue,
        Strategy::FreshChat => Action::StartFreshChat,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_cover_guards_progress_and_recovery() {
        let cfg = Config {
            interval: 30,
            cooldown: 30,
            max_attempts: 3,
            strategy: Strategy::Continue,
        };
        let prior = Snapshot {
            message: Some("same"),
            status: Status::Working,
            at: 0,
            human_question: false,
            human_stop: false,
        };
        let now = Snapshot { at: 30, ..prior };
        let empty = History {
            attempts: 0,
            last_restart: None,
            escalated: false,
        };
        let cases = [
            (None, now, 30, cfg, empty, Action::TakeSnapshot),
            (Some(prior), now, 29, cfg, empty, Action::Noop),
            (
                Some(prior),
                Snapshot {
                    message: Some("changed"),
                    ..now
                },
                30,
                cfg,
                empty,
                Action::TakeSnapshot,
            ),
            (
                Some(prior),
                Snapshot {
                    status: Status::Idle,
                    ..now
                },
                30,
                cfg,
                empty,
                Action::Noop,
            ),
            (
                Some(prior),
                Snapshot {
                    human_question: true,
                    ..now
                },
                30,
                cfg,
                empty,
                Action::Noop,
            ),
            (
                Some(prior),
                Snapshot {
                    human_stop: true,
                    ..now
                },
                30,
                cfg,
                empty,
                Action::Noop,
            ),
            (
                Some(prior),
                Snapshot {
                    message: None,
                    ..now
                },
                30,
                cfg,
                empty,
                Action::Noop,
            ),
            (
                Some(prior),
                now,
                30,
                cfg,
                History {
                    last_restart: Some(20),
                    ..empty
                },
                Action::Noop,
            ),
            (
                Some(prior),
                now,
                30,
                cfg,
                History {
                    attempts: 3,
                    ..empty
                },
                Action::Escalate,
            ),
            (
                Some(prior),
                now,
                30,
                cfg,
                History {
                    attempts: 3,
                    escalated: true,
                    ..empty
                },
                Action::Noop,
            ),
            (Some(prior), now, 30, cfg, empty, Action::StopAndContinue),
            (
                Some(prior),
                now,
                30,
                Config {
                    strategy: Strategy::FreshChat,
                    ..cfg
                },
                empty,
                Action::StartFreshChat,
            ),
        ];
        for (prev, current, time, config, history, expected) in cases {
            assert_eq!(decide(prev, current, time, config, history), expected);
        }
    }
}
