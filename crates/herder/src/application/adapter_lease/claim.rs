//! Claiming a generation for the Rust writer at owner start.
//!
//! `plan` is pure: it reads the journal and whether the exclusive writer lock was acquired,
//! and returns the moves to apply. `claim` is the thin edge: take the lock, read the journal,
//! apply the moves under the journal fence, and hand back the locked file. After the runner's
//! handshake, `Claim::ready` opens the journal for sends, and only for the claimed generation.
//!
//! Writer lock decision: `<resource>.writer.lock` is held by the owner only until the runner
//! is spawned. The runner inherits the descriptor across exec (see `AhapClient`) and keeps it
//! for its whole life, so the lock lives as long as the owner or the runner does. Two
//! consequences: an orphaned runner whose owner died keeps the lock, and a new owner then
//! fails open to reads; and acquiring the lock proves that no writer for this journal is
//! alive. The runner also exits when its stdin reaches EOF, so an orphan normally releases
//! the lock within moments of its owner's death. Descendants of the runner must not inherit
//! the descriptor: it is close-on-exec everywhere except the one spawn that passes it on.
use super::{Journal, Phase, Step, Store, abandoned_create};
use crate::adapters::external_registry::Backend;
use std::{fs, io, os::unix::fs::DirBuilderExt, path::Path};

pub const WRITER_HELD: &str = "writer lock is held by a live runner or owner";
pub const PENDING_FOREIGN: &str = "an unknown-outcome send belongs to another owner";
pub const OWNED_ELSEWHERE: &str = "the journal is owned by a running TypeScript writer";
pub const PHASE_NEEDS_OPERATOR: &str =
    "the journal is mid-lifecycle (draining or stopping); no writer may start until it settles";
pub const NOT_ADVERTISED: &str = "the runner does not advertise the writer contract";
pub const GENERATION_MOVED: &str = "the journal moved past the generation this runner carries";
pub const NOT_STARTING: &str = "the journal is not starting this Rust writer";

/// Whether the exclusive writer lock could be taken: the only proof of exit this module uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lock {
    Acquired,
    Held,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Move {
    Observe(Step),
    Start,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Plan {
    /// Apply in order. `Start` is last whenever it is present.
    Moves(Vec<Move>),
    /// A send from this generation has an unknown outcome. Keep the generation so the
    /// runner's `getMessageAdmission` can reconcile it; nothing is written to the journal.
    Keep,
    Refuse(&'static str),
}

/// Decide the start of a Rust writer from the journal and the lock observation.
pub fn plan(journal: &Journal, lock: Lock) -> Plan {
    use Move::{Observe, Start};
    if lock == Lock::Held {
        return Plan::Refuse(WRITER_HELD);
    }
    if journal.phase == Phase::Starting && journal.http_start.is_some() {
        return Plan::Refuse(OWNED_ELSEWHERE);
    }
    match (&journal.pending, journal.owner) {
        (Some(_), Backend::Rust) => {
            let Some(closed) = abandoned_create(journal, journal.generation) else {
                return Plan::Keep;
            };
            let settled = Journal { pending: None, ..journal.clone() };
            return match plan(&settled, lock) {
                Plan::Moves(moves) => Plan::Moves([vec![Observe(closed)], moves].concat()),
                refused => refused,
            };
        }
        (Some(_), _) => return Plan::Refuse(PENDING_FOREIGN),
        (None, _) => {}
    }
    match (journal.phase, journal.owner) {
        (Phase::Stopped, _) => Plan::Moves(vec![Start]),
        (Phase::Draining, _) if journal.generation == 0 && journal.revision == 0 => {
            Plan::Moves(vec![Observe(Step::FreshReader), Start])
        }
        (Phase::Starting | Phase::Active | Phase::Failed, Backend::Rust) => {
            Plan::Moves(vec![Observe(Step::WriterExited), Start])
        }
        (Phase::Starting | Phase::Active | Phase::Failed, _) => Plan::Refuse(OWNED_ELSEWHERE),
        _ => Plan::Refuse(PHASE_NEEDS_OPERATOR),
    }
}

/// Whether every declared writer method is advertised. The owner reads the runner's own
/// handshake through `supports`; an empty declaration never counts as ready.
pub fn advertises(declared: &[&str], supports: impl Fn(&str) -> bool) -> bool {
    !declared.is_empty() && declared.iter().all(|method| supports(method))
}

/// After the handshake: the journal may open sends only for the claimed Starting generation.
pub fn readiness(
    journal: &Journal,
    generation: u64,
    advertised: bool,
) -> Result<Step, &'static str> {
    if !advertised {
        return Err(NOT_ADVERTISED);
    }
    if journal.generation != generation {
        return Err(GENERATION_MOVED);
    }
    match (journal.phase, journal.owner, &journal.pending) {
        (Phase::Starting, Backend::Rust, None) => Ok(Step::WriterReady),
        _ => Err(NOT_STARTING),
    }
}

/// What the owner keeps after a successful claim: the generation its runner carries, the
/// locked descriptor the runner inherits, and the journal to open once the runner is ready.
pub struct Claim {
    pub generation: u64,
    pub lock: fs::File,
    store: Store,
}

impl Claim {
    /// Open the claimed generation for sends. A refusal leaves the journal in `Starting`,
    /// so sends stay closed until a later claim proves this runner's exit.
    pub fn ready(&self, advertised: bool) -> Result<(), String> {
        let journal = self
            .store
            .load()
            .map_err(|e| format!("journal unreadable: {e}"))?;
        let step = readiness(&journal, self.generation, advertised).map_err(String::from)?;
        self.store
            .lifecycle(&journal, move || Ok(step))
            .map(|_| ())
            .map_err(|e| format!("journal not opened for sends: {e}"))
    }
}

/// Claim the writer slot for `(host, instance)` inside `dir`, creating `dir` with mode 0700.
/// `Err` carries the reason the owner must print before it serves reads only.
pub fn claim_writer(dir: &Path, host: &str, instance: &str) -> Result<Claim, String> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| format!("lease directory unavailable: {e}"))?;
    let store = Store::new(dir, host, instance).map_err(|e| format!("lease store: {e}"))?;
    claim(store)
}

fn claim(store: Store) -> Result<Claim, String> {
    let lock = store
        .writer_lock()
        .map_err(|e| format!("writer lock unavailable: {e}"))?;
    let observed = match crate::application::lock_blip::try_lock(&lock) {
        Ok(()) => Lock::Acquired,
        Err(fs::TryLockError::WouldBlock) => Lock::Held,
        Err(fs::TryLockError::Error(e)) => return Err(format!("writer lock unavailable: {e}")),
    };
    let journal = store
        .load()
        .map_err(|e| format!("journal unreadable: {e}"))?;
    let generation = match plan(&journal, observed) {
        Plan::Refuse(reason) => return Err(reason.into()),
        Plan::Keep => journal.generation,
        Plan::Moves(moves) => apply(&store, journal, moves)?.generation,
    };
    Ok(Claim {
        generation,
        lock,
        store,
    })
}

fn apply(store: &Store, mut journal: Journal, moves: Vec<Move>) -> Result<Journal, String> {
    for step in moves {
        journal = match step {
            Move::Observe(closed @ Step::Closed { .. }) => store.reconcile(&journal, move || Ok(closed)),
            Move::Observe(observed) => store.lifecycle(&journal, move || Ok(observed)),
            Move::Start => store.start(&journal, Backend::Rust, |_| Ok(())),
        }
        .map_err(|e: io::Error| format!("journal transition refused: {e}"))?;
    }
    Ok(journal)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn closed_create(input: &str) -> Step {
        Step::Closed { input: input.into(), receipt: "create-unknown".into() }
    }

    fn journal(
        generation: u64,
        revision: u64,
        owner: Backend,
        phase: Phase,
        pending: Option<&str>,
    ) -> Journal {
        Journal {
            http_start: None,
            resource: "adapter-table".into(),
            generation,
            revision,
            owner,
            phase,
            cursor: 0,
            delivered: BTreeMap::new(),
            aliases: BTreeMap::new(),
            sessions: BTreeMap::new(),
            receipts: BTreeMap::new(),
            pending: pending.map(str::to_owned),
        }
    }

    #[test]
    fn plan_decides_every_phase_from_the_journal_and_the_lock() {
        use Backend::{Rust, Ts};
        use Lock::{Acquired, Held};
        use Move::{Observe, Start};
        use Phase::*;
        let cases: Vec<(&str, Journal, Lock, Plan)> = vec![
            (
                "live writer keeps the lock",
                journal(0, 0, Ts, Draining, None),
                Held,
                Plan::Refuse(WRITER_HELD),
            ),
            (
                "first ever start",
                journal(0, 0, Ts, Draining, None),
                Acquired,
                Plan::Moves(vec![Observe(Step::FreshReader), Start]),
            ),
            (
                "stopped journal opens the next generation",
                journal(3, 9, Rust, Stopped, None),
                Acquired,
                Plan::Moves(vec![Start]),
            ),
            (
                "stopped TS journal hands over to Rust",
                journal(4, 8, Ts, Stopped, None),
                Acquired,
                Plan::Moves(vec![Start]),
            ),
            (
                "dead Starting writer is proven gone",
                journal(1, 4, Rust, Starting, None),
                Acquired,
                Plan::Moves(vec![Observe(Step::WriterExited), Start]),
            ),
            (
                "dead Active writer is proven gone",
                journal(2, 7, Rust, Active, None),
                Acquired,
                Plan::Moves(vec![Observe(Step::WriterExited), Start]),
            ),
            (
                "dead Failed writer is proven gone",
                journal(2, 7, Rust, Failed, None),
                Acquired,
                Plan::Moves(vec![Observe(Step::WriterExited), Start]),
            ),
            (
                "pending send keeps its generation",
                journal(2, 7, Rust, Active, Some("i1")),
                Acquired,
                Plan::Keep,
            ),
            (
                "pending send keeps the generation even if the phase is stopped",
                journal(2, 7, Rust, Stopped, Some("i1")),
                Acquired,
                Plan::Keep,
            ),
            (
                "a create cut by a dead writer is closed and the next generation starts",
                journal(2, 7, Rust, Active, Some("create:t")),
                Acquired,
                Plan::Moves(vec![Observe(closed_create("create:t")), Observe(Step::WriterExited), Start]),
            ),
            (
                "a cut create in a stopped journal is closed too",
                journal(2, 7, Rust, Stopped, Some("create:t")),
                Acquired,
                Plan::Moves(vec![Observe(closed_create("create:t")), Start]),
            ),
            (
                "a held lock keeps a pending create",
                journal(2, 7, Rust, Active, Some("create:t")),
                Held,
                Plan::Refuse(WRITER_HELD),
            ),
            (
                "pending send of another owner is refused",
                journal(2, 7, Ts, Active, Some("i1")),
                Acquired,
                Plan::Refuse(PENDING_FOREIGN),
            ),
            (
                "a held lock refuses before the pending check",
                journal(2, 7, Rust, Active, Some("i1")),
                Held,
                Plan::Refuse(WRITER_HELD),
            ),
            (
                "a running TS writer is not superseded",
                journal(2, 7, Ts, Active, None),
                Acquired,
                Plan::Refuse(OWNED_ELSEWHERE),
            ),
            (
                "draining after a generation waits for its drain",
                journal(2, 7, Rust, Draining, None),
                Acquired,
                Plan::Refuse(PHASE_NEEDS_OPERATOR),
            ),
            (
                "stopping is not a start point",
                journal(2, 7, Rust, Stopping, None),
                Acquired,
                Plan::Refuse(PHASE_NEEDS_OPERATOR),
            ),
            (
                "reading belongs to the offline reader",
                journal(2, 7, Rust, Reading, None),
                Acquired,
                Plan::Refuse(PHASE_NEEDS_OPERATOR),
            ),
        ];
        for (name, journal, lock, expected) in cases {
            assert_eq!(plan(&journal, lock), expected, "{name}");
        }
    }

    #[test]
    fn only_a_pending_create_of_the_own_generation_is_abandoned() {
        let cases = [
            ("own create", Some("create:t"), 2, Some(closed_create("create:t"))),
            ("the journal moved past this runner", Some("create:t"), 1, None),
            ("a runner ahead of the journal", Some("create:t"), 3, None),
            ("a pending send waits for its admission", Some("send:t"), 2, None),
            ("nothing pending", None, 2, None),
        ];
        for (name, pending, generation, expected) in cases {
            let journal = journal(2, 7, Backend::Rust, Phase::Active, pending);
            assert_eq!(abandoned_create(&journal, generation), expected, "{name}");
        }
    }

    #[test]
    fn readiness_opens_only_the_claimed_starting_rust_generation() {
        use Backend::{Rust, Ts};
        use Phase::*;
        let cases: Vec<(&str, Journal, u64, bool, Result<Step, &'static str>)> = vec![
            (
                "handshake without the writer contract",
                journal(1, 2, Rust, Starting, None),
                1,
                false,
                Err(NOT_ADVERTISED),
            ),
            (
                "runner carries an older generation",
                journal(2, 5, Rust, Starting, None),
                1,
                true,
                Err(GENERATION_MOVED),
            ),
            (
                "claimed Starting generation opens",
                journal(1, 2, Rust, Starting, None),
                1,
                true,
                Ok(Step::WriterReady),
            ),
            (
                "already active is not reported twice",
                journal(1, 3, Rust, Active, None),
                1,
                true,
                Err(NOT_STARTING),
            ),
            (
                "a TS journal is not opened by the Rust runner",
                journal(1, 2, Ts, Starting, None),
                1,
                true,
                Err(NOT_STARTING),
            ),
            (
                "a pending send blocks readiness",
                journal(1, 2, Rust, Starting, Some("i1")),
                1,
                true,
                Err(NOT_STARTING),
            ),
        ];
        for (name, journal, generation, advertised, expected) in cases {
            assert_eq!(
                readiness(&journal, generation, advertised),
                expected,
                "{name}"
            );
        }
    }

    #[test]
    fn advertisement_needs_every_declared_method_and_a_declaration() {
        let served = ["sendMessage", "cancelTurn"];
        assert!(advertises(&["sendMessage", "cancelTurn"], |m| served.contains(&m)));
        assert!(!advertises(&["sendMessage", "createSession"], |m| served.contains(&m)));
        assert!(!advertises(&[], |_| true));
    }
}
