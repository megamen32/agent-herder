//! Replay reducer: the pure decision behind every guest effect call.
//!
//! A guest program replays against the journal. A call whose key is journaled
//! is answered from it; any other call is recorded once as pending, in call
//! order, stamped with the journal revision it was issued at. The host owns
//! delivery, persistence and the guest VM; this type holds no I/O.

use crate::exec_receipt::ExecJournal;
use crate::journal::{Journal, LoadedReceipt, journal_response, journal_revision, receipt_to_read};
use crate::model::{PendingCall, StepResult};
use serde_json::{Value, json};

#[derive(Debug, Default)]
pub struct ReplayState {
    journal: Journal,
    pending: Vec<PendingCall>,
}

/// What the guest call needs next.
#[derive(Debug, Clone, PartialEq)]
pub enum Call {
    /// The guest can be answered now.
    Answer(Value),
    /// The host must read this receipt, then call [`ReplayState::answer_receipt`].
    ReadReceipt(ReceiptRead),
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReceiptRead {
    pub key: String,
    pub args: Value,
    pub saved: ExecJournal,
}

impl ReplayState {
    pub fn new(journal: Journal) -> Self {
        Self { journal, pending: Vec::new() }
    }

    /// Decides a call: answered from the journal, a receipt read for the host, or recorded as pending.
    pub fn call(&mut self, key: String, kind: String, args: Value) -> Call {
        if let Some(saved) = self.journal.get(&key) {
            return match receipt_to_read(saved, &args) {
                Some(receipt) => Call::ReadReceipt(ReceiptRead { saved: receipt.clone(), key, args }),
                None => Call::Answer(journal_response(saved, &args, None)),
            };
        }
        if !self.pending.iter().any(|call| call.key == key) {
            let issued_rev = journal_revision(&self.journal);
            self.pending.push(PendingCall { key, kind, args, issued_rev });
        }
        Call::Answer(json!({"done": false}))
    }

    /// Builds the answer once the host has observed the receipt (`None`: it could not be read).
    pub fn answer_receipt(&self, read: &ReceiptRead, loaded: Option<&LoadedReceipt>) -> Value {
        match self.journal.get(&read.key) {
            Some(saved) => journal_response(saved, &read.args, loaded),
            None => json!({"done": false}),
        }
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
        assert_eq!(state.call("a".into(), "ask".into(), json!({})), Call::Answer(json!({"done":true,"ok":true,"value":7})));
        assert!(state.pending().is_empty());
    }

    #[test]
    fn unknown_call_is_pending_once_with_the_issue_revision() {
        let mut state = ReplayState::new(Journal::from([("a".into(), ok(json!(1), 3)), ("b".into(), ok(json!(2), 5))]));
        for _ in 0..2 {
            assert_eq!(state.call("c".into(), "ask".into(), json!({"p":1})), Call::Answer(json!({"done":false})));
        }
        state.call("d".into(), "http".into(), json!(null));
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

    #[test]
    fn prepared_exec_asks_the_host_to_read_its_receipt_then_answers() {
        use crate::exec_receipt::{ExecJournal, PreparedExec, options_hash};
        let args = json!({"argv":["a"]});
        let prepared = PreparedExec { execution_id: "e".into(), options_hash: options_hash(&args), principal: "p".into(), instance: "i".into(), run_id: "r".into(), step_key: "s".into(), policy_generation: "g".into(), timeout_ms: 1 };
        let entry = JournalValue::Exec { native_exec: ExecJournal::completed(prepared), rev: 1, issued_rev: 0 };
        let mut state = ReplayState::new(Journal::from([("x".into(), entry)]));
        let Call::ReadReceipt(read) = state.call("x".into(), "exec".into(), args.clone()) else { panic!("expects a receipt read") };
        assert!(state.pending().is_empty());
        assert_eq!(state.answer_receipt(&read, Some(&Ok(json!("out"))))["value"], "out");
        assert_eq!(state.answer_receipt(&read, None)["error"]["code"], "exec_reconcile_required");
        let other = state.call("x".into(), "exec".into(), json!({"argv":["b"]}));
        assert!(matches!(other, Call::Answer(_)), "changed arguments never read the receipt");
    }
}
