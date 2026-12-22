//! A send that was in flight when its runner process died stays `Sending` for ever: nobody is left to finish or
//! fail it, the session never binds, and every status read of it says "pending" (maha -11, 22.12: the create
//! delivered its prompt, the runner was replaced during the receipt wait). A fresh process owns no send, so at its
//! first look at the store the `Sending` drafts become `Uncertain`, which is what the text binding and the
//! receipt recovery already start from.
use super::store::DraftStore;
use super::types::DraftState;
use std::{collections::HashSet, sync::Mutex};

static RECOVERED: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Pure: whether this process has not yet recovered the store named `key`; records that it has now.
fn first_look(seen: &mut Option<HashSet<String>>, key: &str) -> bool {
    seen.get_or_insert_with(HashSet::new).insert(key.to_owned())
}

impl DraftStore {
    /// Mark the drafts left `Sending` by an earlier process as `Uncertain`; once per process and store.
    pub(in super::super) fn recover_orphaned_sends(&self) -> usize {
        let first = first_look(&mut RECOVERED.lock().unwrap_or_else(|e| e.into_inner()), &self.target_binding);
        if !first {
            return 0;
        }
        self.list()
            .unwrap_or_default()
            .iter()
            .filter(|draft| draft.state == DraftState::Sending)
            .filter(|draft| self.uncertain(&draft.id).is_ok())
            .count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_a_store_is_looked_at_once_per_process() {
        let mut seen = None;
        for (key, expected) in [("a", true), ("a", false), ("b", true), ("b", false), ("a", false)] {
            assert_eq!(first_look(&mut seen, key), expected, "{key}");
        }
    }
}
