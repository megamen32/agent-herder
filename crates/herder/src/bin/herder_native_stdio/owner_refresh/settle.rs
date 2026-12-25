//! Pure: what one finished action means for the next plan, and the state a row shows.
use super::{
    backoff::{self, Failure},
    plan::Action,
    status::State,
};

/// How one action ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Current,
    /// The runner was busy: not a failure, retried on a later pass.
    Waiting,
    Failed(String),
    /// The new runner was tried and rolled back. Trying it again would stop the working runner
    /// again, so it waits until a watched file changes.
    Refused(String),
}

/// Pure: the failure record after an outcome. A success clears it; a busy runner keeps it.
pub fn settle(previous: Option<Failure>, outcome: &Outcome, now_ms: u64) -> Option<Failure> {
    match outcome {
        Outcome::Current => None,
        Outcome::Waiting => previous,
        Outcome::Failed(_) => Some(backoff::after_failure(previous, now_ms)),
        Outcome::Refused(_) => Some(Failure { held: true, ..backoff::after_failure(previous, now_ms) }),
    }
}

/// Pure: an open that found the profile's gate busy is a busy runner, not a failure.
pub fn open_is_busy(kind: Option<std::io::ErrorKind>) -> bool {
    kind == Some(std::io::ErrorKind::WouldBlock)
}

/// Pure: the state and reason a row shows. `down` is the reason a seat is not available,
/// `recorded` what the last action on the instance ended with.
pub fn row_state(
    action: &Action,
    busy: bool,
    down: Option<&str>,
    recorded: Option<&Outcome>,
) -> (State, Option<String>) {
    if busy {
        return (State::Updating, None);
    }
    match action {
        Action::NeedsRestart(reason) => (State::NeedsRestart, Some((*reason).to_owned())),
        Action::Keep => match down {
            Some(reason) => (State::Failed, Some(reason.to_owned())),
            None => (State::Current, None),
        },
        _ => match recorded {
            Some(Outcome::Failed(reason) | Outcome::Refused(reason)) => (State::Failed, Some(reason.clone())),
            Some(Outcome::Waiting) => (State::Waiting, None),
            _ => (State::Updating, None),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_owner::owner_refresh::runner::Launch;
    use std::path::PathBuf;

    fn swap() -> Action {
        Action::Swap(Launch {
            executable: PathBuf::from("/r/v2"),
            args: vec![],
        })
    }

    #[test]
    fn settle_table() {
        let old = Some(Failure { attempts: 2, at_ms: 100, held: false });
        let cases = vec![
            ("success clears", old, Outcome::Current, None),
            ("busy keeps the record", old, Outcome::Waiting, old),
            ("busy with no record stays empty", None, Outcome::Waiting, None),
            (
                "failure counts up",
                old,
                Outcome::Failed("x".into()),
                Some(Failure { attempts: 3, at_ms: 999, held: false }),
            ),
            (
                "a rolled back runner is held",
                None,
                Outcome::Refused("x".into()),
                Some(Failure { attempts: 1, at_ms: 999, held: true }),
            ),
            (
                "first failure",
                None,
                Outcome::Failed("x".into()),
                Some(Failure { attempts: 1, at_ms: 999, held: false }),
            ),
        ];
        for (name, previous, outcome, want) in cases {
            assert_eq!(settle(previous, &outcome, 999), want, "{name}");
        }
    }

    #[test]
    fn busy_gate_is_not_a_failure() {
        use std::io::ErrorKind;
        let cases = [
            (Some(ErrorKind::WouldBlock), true),
            (Some(ErrorKind::PermissionDenied), false),
            (None, false),
        ];
        for (kind, want) in cases {
            assert_eq!(open_is_busy(kind), want, "{kind:?}");
        }
    }

    #[test]
    fn row_table() {
        let failed = Outcome::Failed("boom".into());
        let refused = Outcome::Refused("rolled back".into());
        let cases: Vec<(&str, Action, bool, Option<&str>, Option<&Outcome>, (State, Option<String>))> = vec![
            ("busy shows updating", swap(), true, None, Some(&failed), (State::Updating, None)),
            ("keep and up is current", Action::Keep, false, None, None, (State::Current, None)),
            (
                "keep and down shows the startup reason",
                Action::Keep,
                false,
                Some("adapter down"),
                None,
                (State::Failed, Some("adapter down".into())),
            ),
            (
                "needs restart shows its reason",
                Action::NeedsRestart("removal"),
                false,
                None,
                None,
                (State::NeedsRestart, Some("removal".into())),
            ),
            (
                "work that failed shows the failure while it waits",
                Action::Reconnect,
                false,
                Some("down"),
                Some(&failed),
                (State::Failed, Some("boom".into())),
            ),
            (
                "a rolled back runner shows why",
                swap(),
                false,
                None,
                Some(&refused),
                (State::Failed, Some("rolled back".into())),
            ),
            (
                "work waiting on a busy runner",
                swap(),
                false,
                None,
                Some(&Outcome::Waiting),
                (State::Waiting, None),
            ),
            ("work not yet started is updating", swap(), false, None, None, (State::Updating, None)),
        ];
        for (name, action, busy, down, recorded, want) in cases {
            assert_eq!(row_state(&action, busy, down, recorded), want, "{name}");
        }
    }
}
