//! The end of herder: every runner is told that nobody will ask it anything more (EOF on its stdin) and gets a bounded time to
//! finish the call in hand and to release what it owns. Before this the process left at once and systemd killed the runners
//! two seconds after the stop began (live 26.12.2026 22:33), whatever cleanup they had planned.
use super::{shutdown::wait_until, side::Side};
use std::{
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// The longest wait for the runners. A browser runner cleans up for at most 10 s.
const PATIENCE: Duration = Duration::from_secs(12);

/// Pure: how long the runners may take when `left` remains before the process has to be gone.
pub fn patience(left: Duration) -> Duration {
    PATIENCE.min(left)
}

/// Pure: whether a runner whose connection failed is killed. Once herder is leaving, it is finishing its work instead, and
/// whatever is left of it ends with the unit.
pub(super) fn kills(leaving: bool) -> bool {
    !leaving
}

/// Pure: whether a runner is waited for: not when it left by itself (`eof`) or herder had ended it before (`ended`; the
/// end of its output is then not always seen).
fn awaited(eof: bool, ended: bool) -> bool {
    !eof && !ended
}

struct Runner {
    instance: String,
    side: Weak<Side>,
    /// Set when the runner closed its stdout.
    eof: Arc<AtomicBool>,
}

impl Runner {
    fn awaited(&self) -> bool {
        // Without its side nobody holds the connection any more: it was ended with it.
        awaited(self.eof.load(Ordering::Acquire), self.side.upgrade().is_none_or(|side| side.ended()))
    }
}

static RUNNERS: Mutex<Vec<Runner>> = Mutex::new(Vec::new());
static LEAVING: AtomicBool = AtomicBool::new(false);

/// Whether herder is ending: no runner is started, asked or killed from here on.
pub(super) fn leaving() -> bool {
    LEAVING.load(Ordering::SeqCst)
}

/// Remembers a runner that was just started.
pub(super) fn remember(instance: &str, side: &Arc<Side>, eof: &Arc<AtomicBool>) {
    let mut runners = RUNNERS.lock().unwrap_or_else(PoisonError::into_inner);
    runners.retain(Runner::awaited);
    runners.push(Runner { instance: instance.to_owned(), side: Arc::downgrade(side), eof: eof.clone() });
    // One that started while the others were already sent away goes with them.
    if leaving() {
        side.hang_up();
    }
}

/// Effect: ends every runner of this process and waits up to `patience` for them together. Returns the instances whose
/// runner has not left by then. For the end of the process only: no runner works after it.
pub fn dismiss_all(patience: Duration) -> Vec<String> {
    LEAVING.store(true, Ordering::SeqCst);
    let runners = std::mem::take(&mut *RUNNERS.lock().unwrap_or_else(PoisonError::into_inner));
    for side in runners.iter().filter_map(|runner| runner.side.upgrade()) {
        side.hang_up();
    }
    wait_until(patience, || !runners.iter().any(Runner::awaited));
    runners.into_iter().filter(Runner::awaited).map(|runner| runner.instance).collect()
}

#[test]
fn table_a_leaving_herder_kills_nobody_and_waits_only_for_the_living() {
    assert!(kills(false) && !kills(true));
    for (eof, ended, expected) in [(false, false, true), (true, false, false), (false, true, false), (true, true, false)] {
        assert_eq!(awaited(eof, ended), expected, "eof={eof} ended={ended}");
    }
}

#[test]
fn table_the_runners_never_get_more_than_what_is_left() {
    for (left, expected) in [(23, 12), (12, 12), (3, 3), (0, 0)] {
        assert_eq!(patience(Duration::from_secs(left)), Duration::from_secs(expected), "{left}");
    }
}
