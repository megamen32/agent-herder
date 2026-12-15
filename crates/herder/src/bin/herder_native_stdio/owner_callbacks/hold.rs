//! Which observed turns a parent hears. A child that continues on its own
//! reports its final answer only: a finished turn is held while the watchdog
//! may still send «продолжай» after it.
use super::{BoundOwner, read_store};
use herder::{
    application::scoped_stop::wait_automation::watchdog::callback,
    domain::auto_continue::callback::{Gate, holds},
};
use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};

/// A chat parent hears only the newest outcome of a child. Every message lands
/// in a person's chat, so turns a newer turn already superseded are history:
/// a restart forgets which children it has read and would otherwise replay
/// each old failure as a fresh message.
pub(super) fn reportable<T>(turns: impl Iterator<Item = T>, chat_parent: bool) -> Vec<T> {
    if chat_parent {
        turns.last().into_iter().collect()
    } else {
        turns.collect()
    }
}

/// The child's gate, read with the configuration of the watchdog in this
/// process. A read that fails holds nothing.
pub(super) fn gate(binding: &BoundOwner, child: &str) -> Gate {
    let applies = callback::continues(
        std::env::var("AGENT_HERDER_STALL_WATCHDOG").ok().as_deref(),
        std::env::var("AGENT_HERDER_CHATGPT_AUTO_CONTINUE").ok().as_deref(),
        herder::adapters::ahap_dispatch::manifest::caps(&binding.harness).single_turn,
        child,
    );
    read_store(&binding.policy)
        .ok()
        .and_then(|db| {
            callback::gate(
                &db,
                &binding.policy.principal.0,
                &binding.instance.instance_id,
                child,
                applies,
            )
            .ok()
        })
        .unwrap_or_default()
}

/// The watchdog's reason to stop, appended to the final answer it is about.
pub(super) fn note(gate: &Gate) -> String {
    herder::domain::auto_continue::callback::suffix(gate)
        .map(|note| format!("\n\n[Herder] {note}"))
        .unwrap_or_default()
}

static HELD: OnceLock<Mutex<HashMap<(String, String), u64>>> = OnceLock::new();

/// Whether to hold a turn now. The grace counts from the first time this
/// child's newest input was looked at. One clock per child is kept.
pub(super) fn held(child: &str, gate: &Gate, status: &str, now_ms: u64) -> bool {
    let Some(latest) = gate.latest.clone() else {
        return false;
    };
    let mut map = HELD
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let key = (child.to_owned(), latest);
    // Only the newest input of a child can be held; older ones never come back.
    map.retain(|(c, input), _| c != child || *input == key.1);
    // The clock is kept until the input changes, so a callback that could not
    // be stored after the grace is not held again for a fresh grace.
    let since = *map.entry(key).or_insert(now_ms);
    holds(gate, status == "completed", now_ms.saturating_sub(since))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_parent_hears_only_the_newest_outcome() {
        assert_eq!(reportable(["old", "older", "newest"].into_iter(), true), ["newest"]);
        assert!(reportable(std::iter::empty::<&str>(), true).is_empty());
    }

    #[test]
    fn a_session_parent_still_hears_every_turn() {
        assert_eq!(reportable(["a", "b"].into_iter(), false), ["a", "b"]);
    }
}
