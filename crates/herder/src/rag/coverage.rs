//! How many registered sessions the semantic index sees, holds, still has to
//! read and refuses, with the reason for every kind of refusal. Pure counts:
//! the worker records outcomes, the settings view shows the last published copy.
use serde::Serialize;
use std::collections::BTreeMap;

/// A due source before its first attempt in this sweep.
pub(super) const QUEUED: &str = "queued for indexing";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Coverage {
    /// Registered sessions looked at in this sweep.
    pub seen: usize,
    /// Sessions whose vectors match the current word index text.
    pub indexed: usize,
    pub partial: usize,
    /// Sessions still to be read or retried, by reason.
    pub waiting: usize,
    pub waiting_reasons: BTreeMap<String, usize>,
    /// Sessions (or whole owner profiles) refused, by reason.
    pub refused: usize,
    pub refused_profiles: usize,
    /// Owner profiles with additional, unexamined registry candidates.
    /// Their session count is unknown, not a refused or indexed count.
    pub truncated_profiles: usize,
    pub refused_reasons: BTreeMap<String, usize>,
    /// The sweep has finished processing the bounded observations.
    pub complete: bool,
}

fn add(map: &mut BTreeMap<String, usize>, reason: &str) {
    *map.entry(reason.to_owned()).or_default() += 1;
}
fn take(map: &mut BTreeMap<String, usize>, reason: &str) -> bool {
    let Some(count) = map.get_mut(reason) else { return false; };
    *count -= 1;
    if *count == 0 { map.remove(reason); }
    true
}

/// What happened to one due source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Indexed,
    Retry(&'static str),
    Refused(&'static str),
}

/// Errors that will not go away on the next sweep without a registration or
/// settings change; everything else is retried.
pub(super) fn outcome(result: Result<(), &'static str>) -> Outcome {
    match result {
        Ok(()) => Outcome::Indexed,
        Err(reason @ ("RAG scope denied" | "RAG source identity mismatch" | "RAG source too large or ambiguous")) => Outcome::Refused(reason),
        Err(reason) => Outcome::Retry(reason),
    }
}

impl Coverage {
    pub(super) fn refuse(&mut self, reason: &str) {
        self.seen += 1;
        self.refused += 1;
        add(&mut self.refused_reasons, reason);
    }
    /// A whole owner profile could not be looked at; its sessions are unknown.
    pub(super) fn refuse_profile(&mut self, reason: &str) {
        self.refused_profiles += 1;
        add(&mut self.refused_reasons, &format!("owner profile: {reason}"));
    }
    pub(super) fn observe_registry_limit(&mut self, truncated: bool) {
        self.truncated_profiles += usize::from(truncated);
    }
    pub(super) fn current(&mut self, partial: bool) {
        self.seen += 1;
        self.indexed += 1;
        self.partial += usize::from(partial);
    }
    pub(super) fn due(&mut self, partial: bool) {
        self.seen += 1;
        self.waiting += 1;
        self.partial += usize::from(partial);
        add(&mut self.waiting_reasons, QUEUED);
    }
    /// A discovered source deferred before it is queued. It is not current.
    pub(super) fn defer(&mut self, partial: bool, reason: &str) {
        self.seen += 1;
        self.waiting += 1;
        self.partial += usize::from(partial);
        add(&mut self.waiting_reasons, reason);
    }
    /// Moves one queued source to where its attempt left it.
    pub(super) fn settle(&mut self, outcome: Outcome) {
        if !take(&mut self.waiting_reasons, QUEUED) { return; }
        match outcome {
            Outcome::Indexed => { self.waiting -= 1; self.indexed += 1; }
            Outcome::Retry(reason) => add(&mut self.waiting_reasons, reason),
            Outcome::Refused(reason) => { self.waiting -= 1; self.refused += 1; add(&mut self.refused_reasons, reason); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_session_lands_in_exactly_one_count_with_its_reason() {
        let mut coverage = Coverage::default();
        coverage.current(true);
        coverage.refuse("no text in the word index yet");
        coverage.refuse("no text in the word index yet");
        for _ in 0..3 { coverage.due(false); }
        coverage.settle(outcome(Ok(())));
        coverage.settle(outcome(Err("embeddings unavailable")));
        coverage.settle(outcome(Err("RAG scope denied")));
        coverage.settle(Outcome::Indexed); // nothing queued is left
        coverage.refuse_profile("RAG scope not private");
        assert_eq!((coverage.seen, coverage.indexed, coverage.partial, coverage.waiting, coverage.refused, coverage.refused_profiles), (6, 2, 1, 1, 3, 1));
        assert_eq!(coverage.waiting_reasons, BTreeMap::from([("embeddings unavailable".into(), 1)]));
        assert_eq!(coverage.refused_reasons, BTreeMap::from([
            ("RAG scope denied".into(), 1),
            ("no text in the word index yet".into(), 2),
            ("owner profile: RAG scope not private".into(), 1),
        ]));
    }
    #[test]
    fn deferred_quiet_candidate_is_waiting_not_indexed_and_not_queued() {
        let mut coverage = Coverage::default();
        coverage.defer(true, "RAG source quiet period");
        coverage.settle(Outcome::Indexed); // no queued source
        assert_eq!((coverage.seen, coverage.indexed, coverage.partial, coverage.waiting), (1, 0, 1, 1));
        assert_eq!(coverage.waiting_reasons, BTreeMap::from([("RAG source quiet period".into(), 1)]));
    }
    #[test]
    fn finishing_a_bounded_sweep_does_not_count_unknown_sessions_as_indexed() {
        let mut coverage = Coverage::default();
        coverage.observe_registry_limit(true);
        coverage.observe_registry_limit(false);
        coverage.current(false);
        coverage.complete = true;
        assert_eq!((coverage.seen, coverage.indexed, coverage.refused), (1, 1, 0));
        assert_eq!(coverage.truncated_profiles, 1);
        assert!(coverage.complete); // work done, not proof of full corpus coverage
        assert_eq!(serde_json::to_value(&coverage).unwrap()["truncated_profiles"], 1);
    }
    #[test]
    fn truncated_profiles_and_deferred_revisions_remain_independent() {
        let mut coverage = Coverage::default();
        coverage.observe_registry_limit(true);
        coverage.observe_registry_limit(false);
        coverage.current(false);
        coverage.defer(true, "RAG source quiet period");
        coverage.due(false);
        coverage.settle(Outcome::Indexed);
        coverage.complete = true;
        assert_eq!((coverage.seen, coverage.indexed, coverage.waiting, coverage.refused), (3, 2, 1, 0));
        assert_eq!(coverage.truncated_profiles, 1);
        assert_eq!(coverage.partial, 1);
        assert_eq!(coverage.waiting_reasons, BTreeMap::from([("RAG source quiet period".into(), 1)]));
        let serialized = serde_json::to_value(&coverage).unwrap();
        assert_eq!(serialized["waiting"], 1);
        assert_eq!(serialized["indexed"], 2);
        assert_eq!(serialized["truncated_profiles"], 1);
        assert_eq!(serialized["waiting_reasons"]["RAG source quiet period"], 1);
    }
    #[test]
    fn a_changed_revision_stays_waiting_after_an_old_batch_finishes() {
        let mut coverage = Coverage::default();
        coverage.due(false);
        coverage.settle(outcome(Err("RAG source changed during read")));
        assert_eq!((coverage.indexed, coverage.waiting), (0, 1));
    }
}
