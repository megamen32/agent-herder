//! Start admission. A chat start that the tick claimed (`Active` with no `run_id`) gets its
//! workflow job record through `DiscoveryEdge::admit`, and the returned id is saved into
//! `Active.run_id` by a CAS write. `decide` and `with_run_id` are pure; `admit` is the effect loop.
//! Retrying is safe: `admit` is keyed by the start's manual key, so a second call returns the
//! same job id instead of starting another run.
use super::{
    CasToken, ChatRecord, DiscoveryEdge,
    live_run::{Commit, commit_decision, ATTEMPTS},
};

/// Pure: the run key of the claimed start that still needs a job record. A start whose chat has
/// been switched off is not admitted.
pub fn decide(record: &ChatRecord) -> Option<String> {
    let active = record.active.as_ref()?;
    (active.run_id.is_none() && !active.off_requested).then(|| active.start.manual_key.clone())
}

/// Pure: the record with the admitted job id stored on the matching active start, one revision
/// ahead. `None` when that start is not the active one or already has an id.
pub fn with_run_id(record: &ChatRecord, run_key: &str, run_id: &str) -> Option<ChatRecord> {
    let active = record.active.as_ref()?;
    if active.run_id.is_some() || active.start.manual_key != run_key || run_id.is_empty() {
        return None;
    }
    let mut next = record.clone();
    if let Some(active) = next.active.as_mut() {
        active.run_id = Some(run_id.to_owned());
    }
    next.version += 1;
    Some(next)
}

/// What one admission attempt ended with. Only `CasExhausted` is a failure: the run has a job
/// record that the chat does not yet store, and the next tick admits it again with the same key.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The job id is stored in `Active.run_id`.
    Stored(String),
    /// Nothing to admit any more: no claimed start, already admitted, or switched off.
    NotNeeded,
    /// Every CAS attempt lost a race; the job record exists but the chat does not point at it yet.
    CasExhausted,
}

/// Pure: the step result of an admission, as the run reports it.
pub fn result(outcome: &Outcome) -> Result<(), String> {
    match outcome {
        Outcome::Stored(_) | Outcome::NotNeeded => Ok(()),
        Outcome::CasExhausted => Err("admission not stored after the CAS limit; the next tick admits it again".into()),
    }
}

/// Effect: admit the claimed start of one chat and store the job id in the chat record.
pub fn admit<S: DiscoveryEdge>(store: &S, profile: &str, chat: &str) -> Result<Outcome, S::Error> {
    for attempt in 0..ATTEMPTS {
        let (record, token): (ChatRecord, CasToken) = store.load(profile, chat)?;
        let Some(run_key) = decide(&record) else { return Ok(Outcome::NotNeeded) };
        let Some(start) = record.active.as_ref().map(|active| active.start.clone()) else {
            return Ok(Outcome::NotNeeded);
        };
        let run_id = store.admit(&start)?;
        let Some(next) = with_run_id(&record, &run_key, &run_id) else { return Ok(Outcome::NotNeeded) };
        match commit_decision(store.compare_and_set(&next, token)?, attempt) {
            Commit::Saved => return Ok(Outcome::Stored(run_id)),
            Commit::Retry => continue,
            Commit::Conflict => break,
        }
    }
    Ok(Outcome::CasExhausted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::{Active, Start};
    use std::cell::{Cell, RefCell};

    fn start(key: &str) -> Start {
        Start {
            command_id: format!("cmd-{key}"),
            manual_key: key.into(),
            hint: None,
            goal: None,
            preceding: vec![],
            previous_answer: None,
            blocked_reason: None,
            moves: 0,
        }
    }

    fn chat(run_id: Option<&str>, off_requested: bool, key: &str) -> ChatRecord {
        let mut record = ChatRecord::new("maha", "chat-1");
        record.version = 3;
        record.active = Some(Active { start: start(key), off_requested, run_id: run_id.map(str::to_owned) });
        record
    }

    #[test]
    fn autopilot_live_admit_decide_table() {
        let cases = [
            (ChatRecord::new("maha", "chat-1"), None),
            (chat(None, false, "k1"), Some("k1")),
            (chat(Some("job-1"), false, "k1"), None),
            (chat(None, true, "k1"), None),
        ];
        for (record, expected) in cases {
            assert_eq!(decide(&record).as_deref(), expected, "{:?}", record.active);
        }
    }

    #[test]
    fn autopilot_live_admit_with_run_id_table() {
        let open = chat(None, false, "k1");
        let stored = with_run_id(&open, "k1", "job-1").expect("admitted");
        assert_eq!(stored.version, 4);
        assert_eq!(stored.active.as_ref().unwrap().run_id.as_deref(), Some("job-1"));
        assert_eq!(stored.active.as_ref().unwrap().start.manual_key, "k1");
        assert_eq!(with_run_id(&open, "other", "job-1"), None);
        assert_eq!(with_run_id(&open, "k1", ""), None);
        assert_eq!(with_run_id(&chat(Some("job-0"), false, "k1"), "k1", "job-1"), None);
        assert_eq!(with_run_id(&ChatRecord::new("maha", "chat-1"), "k1", "job-1"), None);
    }

    /// Fake store with the workflow edge's CAS rule; `admit` counts calls and returns one job id.
    struct Store {
        stored: RefCell<ChatRecord>,
        admits: Cell<usize>,
        conflicts: Cell<usize>,
    }

    impl DiscoveryEdge for Store {
        type Error = String;
        fn load(&self, _: &str, _: &str) -> Result<(ChatRecord, CasToken), String> {
            let record = self.stored.borrow().clone();
            let token = CasToken { revision: record.version, existed: true, lifetime: None };
            Ok((record, token))
        }
        fn compare_and_set(&self, record: &ChatRecord, expected: CasToken) -> Result<bool, String> {
            if self.conflicts.get() > 0 {
                self.conflicts.set(self.conflicts.get() - 1);
                return Ok(false);
            }
            let mut stored = self.stored.borrow_mut();
            if expected.revision != stored.version || record.version != expected.revision + 1 {
                return Ok(false);
            }
            *stored = record.clone();
            Ok(true)
        }
        fn admit(&self, start: &Start) -> Result<String, String> {
            self.admits.set(self.admits.get() + 1);
            Ok(format!("job-for-{}", start.manual_key))
        }
    }

    fn store(record: ChatRecord, conflicts: usize) -> Store {
        Store { stored: RefCell::new(record), admits: Cell::new(0), conflicts: Cell::new(conflicts) }
    }

    #[test]
    fn autopilot_live_admit_stores_run_id_once_and_is_idempotent() {
        let s = store(chat(None, false, "k1"), 0);
        assert_eq!(admit(&s, "maha", "chat-1"), Ok(Outcome::Stored("job-for-k1".into())));
        assert_eq!(s.stored.borrow().active.as_ref().unwrap().run_id.as_deref(), Some("job-for-k1"));
        assert_eq!(admit(&s, "maha", "chat-1"), Ok(Outcome::NotNeeded));
        assert_eq!(s.admits.get(), 1);
    }

    #[test]
    fn autopilot_live_admit_retries_a_lost_cas_and_gives_up_after_the_limit() {
        let retried = store(chat(None, false, "k1"), ATTEMPTS - 1);
        assert_eq!(admit(&retried, "maha", "chat-1"), Ok(Outcome::Stored("job-for-k1".into())));
        assert_eq!(retried.admits.get(), ATTEMPTS);

        let blocked = store(chat(None, false, "k1"), ATTEMPTS);
        assert_eq!(admit(&blocked, "maha", "chat-1"), Ok(Outcome::CasExhausted));
        assert_eq!(blocked.stored.borrow().active.as_ref().unwrap().run_id, None);
    }

    #[test]
    fn autopilot_live_admit_outcome_result_table() {
        let cases = [
            (Outcome::Stored("job".into()), true),
            (Outcome::NotNeeded, true),
            (Outcome::CasExhausted, false),
        ];
        for (outcome, ok) in cases {
            assert_eq!(result(&outcome).is_ok(), ok, "{outcome:?}");
        }
    }
}
