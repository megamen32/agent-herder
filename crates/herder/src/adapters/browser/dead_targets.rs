//! Tabs the bridge said are gone (`TAB_NOT_FOUND` on a claim). A chat bound to such a tab is not tried against it again:
//! tab ids are never reused, so the binding cannot come back, and trying it on every read (30 chats, every pass) was a
//! bridge call, a log line and a refusal each time (live 24.12). The record on disk stays as it is; this lives as long as the
//! runner does, which costs one more try per chat after a restart.
use std::{collections::HashSet, sync::{Mutex, OnceLock}};

/// The set of gone targets (pure, so that the rule is tested without the process-wide one).
#[derive(Default)]
pub(super) struct Gone(HashSet<String>);

impl Gone {
    pub(super) fn mark(&mut self, target: &str) {
        if self.0.len() > 4096 { self.0.clear(); }
        self.0.insert(target.to_owned());
    }
    pub(super) fn is_gone(&self, target: &str) -> bool {
        self.0.contains(target)
    }
}

fn gone() -> &'static Mutex<Gone> {
    static GONE: OnceLock<Mutex<Gone>> = OnceLock::new();
    GONE.get_or_init(Default::default)
}

/// A no-op in tests: the set is process-wide and tests of one process reuse the same tab ids for different worlds.
pub(in crate::adapters::browser) fn mark(target: &str) {
    if cfg!(test) { return; }
    if let Ok(mut set) = gone().lock() { set.mark(target); }
}

pub(in crate::adapters::browser) fn is_dead(target: &str) -> bool {
    !cfg!(test) && gone().lock().is_ok_and(|set| set.is_gone(target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_the_bridge_called_gone_stays_gone_and_others_are_untouched() {
        let mut set = Gone::default();
        assert!(!set.is_gone("bezbrowser-tab-1"));
        set.mark("bezbrowser-tab-1");
        assert!(set.is_gone("bezbrowser-tab-1") && !set.is_gone("bezbrowser-tab-2"));
    }
}
