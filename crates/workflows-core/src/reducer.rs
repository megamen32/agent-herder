//! Replay reducer: the pure decision behind every guest effect call.
//!
//! A guest program replays against the journal. A call whose key is journaled
//! is answered from it; any other call is recorded once as pending, in call
//! order, stamped with the journal revision it was issued at. The host owns
//! delivery, persistence and the guest VM; this type holds no I/O.

use crate::journal::{Journal, ReplayLoader, journal_response, journal_revision};
use crate::model::{PendingCall, StepResult};
use serde_json::{Value, json};

#[derive(Debug, Default)]
pub struct ReplayState {
    journal: Journal,
    pending: Vec<PendingCall>,
}

impl ReplayState {
    pub fn new(journal: Journal) -> Self {
        Self { journal, pending: Vec::new() }
    }

    /// Answers a call from the journal, or records it as pending and answers `{"done":false}`.
    pub fn call(&mut self, key: String, kind: String, args: Value, loader: Option<&ReplayLoader>) -> Value {
        if let Some(saved) = self.journal.get(&key) {
            return journal_response(saved, &args, loader);
        }
        if !self.pending.iter().any(|call| call.key == key) {
            let issued_rev = journal_revision(&self.journal);
            self.pending.push(PendingCall { key, kind, args, issued_rev });
        }
        json!({"done": false})
    }

    /// Reads a journaled entry without recording an effect.
    pub fn lookup(&self, key: &str) -> Value {
        match self.journal.get(key) {
            Some(saved) => journal_response(saved, &Value::Null, None),
            None => json!({"done": false}),
        }
    }

    pub fn into_pending(self) -> Vec<PendingCall> {
        self.pending
    }

    pub fn pending(&self) -> &[PendingCall] {
        &self.pending
    }
}

/// Maps the guest's outcome and the recorded pending calls to a step result.
pub fn finish(result: Result<(Option<String>, Option<Value>), String>, pending: Vec<PendingCall>) -> StepResult {
    match result {
        Err(error) => StepResult::Failed(error),
        Ok((Some(error), _)) => StepResult::Failed(error),
        Ok((None, Some(value))) => StepResult::Completed(value),
        // No result and nothing pending means main returned undefined: the run is complete.
        Ok((None, None)) if pending.is_empty() => StepResult::Completed(Value::Null),
        Ok((None, None)) => StepResult::Suspended(pending),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::JournalValue;

    fn ok(value: Value, rev: u64) -> JournalValue {
        JournalValue::Ok { ok: true, value, rev, issued_rev: 0 }
    }

    #[test]
    fn journaled_call_is_answered_and_not_pending() {
        let mut state = ReplayState::new(Journal::from([("a".into(), ok(json!(7), 3))]));
        assert_eq!(state.call("a".into(), "ask".into(), json!({}), None), json!({"done":true,"ok":true,"value":7}));
        assert!(state.pending().is_empty());
    }

    #[test]
    fn unknown_call_is_pending_once_with_the_issue_revision() {
        let mut state = ReplayState::new(Journal::from([("a".into(), ok(json!(1), 3)), ("b".into(), ok(json!(2), 5))]));
        for _ in 0..2 {
            assert_eq!(state.call("c".into(), "ask".into(), json!({"p":1}), None), json!({"done":false}));
        }
        state.call("d".into(), "http".into(), json!(null), None);
        let pending = state.into_pending();
        assert_eq!(pending.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(), ["c", "d"]);
        assert!(pending.iter().all(|call| call.issued_rev == 5));
        assert_eq!(pending[0].args, json!({"p":1}));
    }

    #[test]
    fn lookup_never_records_a_call() {
        let state = ReplayState::new(Journal::from([("a".into(), ok(json!(1), 1))]));
        assert_eq!(state.lookup("a")["ok"], true);
        assert_eq!(state.lookup("missing"), json!({"done": false}));
        assert!(state.pending().is_empty());
    }

    #[test]
    fn finish_maps_every_guest_outcome() {
        let call = PendingCall { key: "k".into(), kind: "ask".into(), args: json!(null), issued_rev: 0 };
        assert_eq!(finish(Err("boom".into()), vec![]), StepResult::Failed("boom".into()));
        assert_eq!(finish(Ok((Some("e".into()), Some(json!(1)))), vec![]), StepResult::Failed("e".into()));
        assert_eq!(finish(Ok((None, Some(json!(1)))), vec![call.clone()]), StepResult::Completed(json!(1)));
        assert_eq!(finish(Ok((None, None)), vec![]), StepResult::Completed(json!(null)));
        assert_eq!(finish(Ok((None, None)), vec![call.clone()]), StepResult::Suspended(vec![call]));
    }
}
