//! Tabs the bridge said are gone (`TAB_NOT_FOUND` on a claim). A chat bound to such a tab is not tried against it again:
//! tab ids are never reused, so the binding cannot come back, and trying it on every read (30 chats, every pass) was a
//! bridge call, a log line and a refusal each time (live 24.12). The record on disk stays as it is; this lives as long as the
//! runner does, which costs one more try per chat after a restart.
use std::{collections::HashSet, sync::{Mutex, OnceLock}};

fn dead() -> &'static Mutex<HashSet<String>> {
    static DEAD: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    DEAD.get_or_init(Default::default)
}

pub(in crate::adapters::browser) fn mark(target: &str) {
    if let Ok(mut set) = dead().lock() {
        if set.len() > 4096 { set.clear(); }
        set.insert(target.to_owned());
    }
}

pub(in crate::adapters::browser) fn is_dead(target: &str) -> bool {
    dead().lock().is_ok_and(|set| set.contains(target))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_target_the_bridge_called_gone_stays_gone_and_others_are_untouched() {
        assert!(!is_dead("bezbrowser-tab-1"));
        mark("bezbrowser-tab-1");
        assert!(is_dead("bezbrowser-tab-1") && !is_dead("bezbrowser-tab-2"));
    }
}
