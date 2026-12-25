//! Pure planner: what each instance needs, given the seats that run now and the profiles that
//! are wanted. Effects (swap, reconnect, add) are decided here and carried out in run.rs.
use super::{
    backoff::{self, Failure},
    runner::Launch,
};
use std::collections::HashSet;

/// What kind of runner a seat has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Runner {
    /// An AHAP runner that may be replaced in place.
    Swappable,
    /// An AHAP runner that holds a writer lease: it stays as it is until a restart.
    Leased,
    /// No AHAP client behind the owner.
    None,
}

impl Runner {
    /// The name the status document gives to outside tools.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Swappable => "swappable",
            Self::Leased => "leased",
            Self::None => "none",
        }
    }
}

/// One running owner, as the planner sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seat {
    pub instance: String,
    pub principal: String,
    pub fingerprint: Option<String>,
    pub launch: Option<Launch>,
    pub available: bool,
    pub runner: Runner,
    /// Why the owner is down, when it is.
    pub reason: Option<String>,
}

/// One profile that the process should run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub instance: String,
    pub principal: String,
    pub fingerprint: String,
    pub launch: Option<Launch>,
    /// Starting it means a production claim, which only a restart can make.
    pub needs_claim: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Keep,
    Swap(Launch),
    Add,
    Reconnect,
    NeedsRestart(&'static str),
}

impl Action {
    /// Work that changes a running seat or starts one.
    pub fn is_work(&self) -> bool {
        matches!(self, Self::Swap(_) | Self::Add | Self::Reconnect)
    }
}

/// Pure: the action for a seat that is wanted again.
fn decide(seat: &Seat, want: &Wanted) -> Action {
    let has_runner = seat.runner != Runner::None;
    if seat.fingerprint.as_deref() != Some(want.fingerprint.as_str()) {
        return if !seat.available && has_runner {
            Action::Reconnect
        } else {
            Action::NeedsRestart("profile settings changed")
        };
    }
    if !seat.available && has_runner {
        return Action::Reconnect;
    }
    if seat.launch == want.launch {
        return Action::Keep;
    }
    match (seat.runner, want.launch.clone()) {
        (Runner::Swappable, Some(launch)) => Action::Swap(launch),
        (Runner::Leased, _) => Action::NeedsRestart("runner holds a writer lease"),
        _ => Action::NeedsRestart("runner cannot be replaced"),
    }
}

/// Pure: one row per wanted instance, then one per seat no longer wanted.
pub fn plan(seats: &[Seat], wanted: &[Wanted]) -> Vec<(String, Action)> {
    let mut rows: Vec<(String, Action)> = wanted
        .iter()
        .map(|want| {
            let action = match seats.iter().find(|seat| seat.instance == want.instance) {
                Some(seat) => decide(seat, want),
                None if want.needs_claim => Action::NeedsRestart("needs production claim"),
                None => Action::Add,
            };
            (want.instance.clone(), action)
        })
        .collect();
    rows.extend(
        seats
            .iter()
            .filter(|seat| !wanted.iter().any(|want| want.instance == seat.instance))
            .map(|seat| (seat.instance.clone(), Action::NeedsRestart("removal"))),
    );
    rows
}

/// Pure: whether a planned action may start now. Work waits while the same instance is busy
/// and until the backoff of its last failure is over.
pub fn may_start(action: &Action, busy: bool, failure: Option<Failure>, now_ms: u64) -> bool {
    action.is_work() && !busy && backoff::due(failure, now_ms)
}

/// Pure: the rows whose work may start now, given what is busy and what failed before.
pub fn startable<'a>(
    rows: &'a [(String, Action)],
    busy: &HashSet<String>,
    failure: impl Fn(&str) -> Option<Failure>,
    now_ms: u64,
) -> Vec<&'a (String, Action)> {
    rows.iter()
        .filter(|(instance, action)| {
            may_start(action, busy.contains(instance), failure(instance), now_ms)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn launch(exe: &str) -> Launch {
        Launch {
            executable: PathBuf::from(exe),
            args: vec!["/s.py".into()],
        }
    }

    fn seat(runner: Runner, available: bool, exe: &str) -> Seat {
        Seat {
            instance: "a".into(),
            principal: "p".into(),
            fingerprint: Some("f1".into()),
            launch: Some(launch(exe)),
            available,
            runner,
            reason: None,
        }
    }

    fn want(exe: &str, fingerprint: &str, needs_claim: bool) -> Wanted {
        Wanted {
            instance: "a".into(),
            principal: "p".into(),
            fingerprint: fingerprint.into(),
            launch: Some(launch(exe)),
            needs_claim,
        }
    }

    #[test]
    fn every_row_of_the_decision() {
        let cases: Vec<(&str, Seat, Wanted, Action)> = vec![
            (
                "same profile and runner keeps running",
                seat(Runner::Swappable, true, "/r/v1"),
                want("/r/v1", "f1", false),
                Action::Keep,
            ),
            (
                "only the executable changed: swap in place",
                seat(Runner::Swappable, true, "/r/v1"),
                want("/r/v2", "f1", false),
                Action::Swap(launch("/r/v2")),
            ),
            (
                "leased runner with a changed launch waits for a restart",
                seat(Runner::Leased, true, "/r/v1"),
                want("/r/v2", "f1", false),
                Action::NeedsRestart("runner holds a writer lease"),
            ),
            (
                "runner without AHAP cannot be swapped",
                seat(Runner::None, true, "/r/v1"),
                want("/r/v2", "f1", false),
                Action::NeedsRestart("runner cannot be replaced"),
            ),
            (
                "down AHAP seat is reconnected with the same profile",
                seat(Runner::Swappable, false, "/r/v1"),
                want("/r/v1", "f1", false),
                Action::Reconnect,
            ),
            (
                "down AHAP seat with a new launch is reconnected too",
                seat(Runner::Swappable, false, "/r/v1"),
                want("/r/v2", "f1", false),
                Action::Reconnect,
            ),
            (
                "down leased seat is reconnected",
                seat(Runner::Leased, false, "/r/v1"),
                want("/r/v1", "f1", false),
                Action::Reconnect,
            ),
            (
                "settings changed on a running seat need a restart",
                seat(Runner::Swappable, true, "/r/v1"),
                want("/r/v1", "f2", false),
                Action::NeedsRestart("profile settings changed"),
            ),
            (
                "settings and launch changed: settings win",
                seat(Runner::Swappable, true, "/r/v1"),
                want("/r/v2", "f2", false),
                Action::NeedsRestart("profile settings changed"),
            ),
            (
                "settings changed on a down AHAP seat reconnect with the new profile",
                seat(Runner::Swappable, false, "/r/v1"),
                want("/r/v1", "f2", false),
                Action::Reconnect,
            ),
            (
                "settings changed on a down seat without AHAP needs a restart",
                seat(Runner::None, false, "/r/v1"),
                want("/r/v1", "f2", false),
                Action::NeedsRestart("profile settings changed"),
            ),
        ];
        for (name, seat, want, expected) in cases {
            assert_eq!(decide(&seat, &want), expected, "{name}");
        }
    }

    #[test]
    fn new_and_removed_instances() {
        let seats = vec![seat(Runner::Swappable, true, "/r/v1")];
        let other = Wanted {
            instance: "b".into(),
            ..want("/r/v1", "f1", false)
        };
        let claimed = Wanted {
            instance: "c".into(),
            ..want("/r/v1", "f1", true)
        };
        let plain = Wanted {
            instance: "d".into(),
            ..want("/r/v1", "f1", false)
        };
        let keep = |name: &str| (name.to_string(), Action::Keep);
        let cases: Vec<(&str, Vec<Wanted>, Vec<(String, Action)>)> = vec![
            (
                "new instance is added",
                vec![want("/r/v1", "f1", false), other],
                vec![keep("a"), ("b".into(), Action::Add)],
            ),
            (
                "new instance that needs a claim waits for a restart",
                vec![want("/r/v1", "f1", false), claimed],
                vec![keep("a"), ("c".into(), Action::NeedsRestart("needs production claim"))],
            ),
            (
                "instance no longer wanted is kept with a removal note",
                vec![plain],
                vec![("d".into(), Action::Add), ("a".into(), Action::NeedsRestart("removal"))],
            ),
            ("nothing wanted: the running seat gets the removal note", vec![], vec![("a".into(), Action::NeedsRestart("removal"))]),
        ];
        for (name, wanted, expected) in cases {
            assert_eq!(plan(&seats, &wanted), expected, "{name}");
        }
    }

    #[test]
    fn startable_waits_for_busy_and_backoff() {
        let rows = vec![
            ("a".to_string(), Action::Swap(launch("/r/v2"))),
            ("b".to_string(), Action::Reconnect),
            ("c".to_string(), Action::Keep),
            ("d".to_string(), Action::Add),
        ];
        let busy: HashSet<String> = ["d".to_string()].into_iter().collect();
        let failed_b = Failure { attempts: 1, at_ms: 1_000, held: false };
        let failing = |name: &str| (name == "b").then_some(failed_b);
        let names = |now: u64| -> Vec<String> {
            startable(&rows, &busy, failing, now)
                .into_iter()
                .map(|(name, _)| name.clone())
                .collect()
        };
        assert_eq!(names(1_000), vec!["a"]);
        assert_eq!(names(31_000), vec!["a", "b"]);
    }
}
