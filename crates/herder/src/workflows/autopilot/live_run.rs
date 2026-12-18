//! One run step per chat: load, plan (pure), commit by CAS, then execute the Steps.
//! Steps run only after the new record is durably saved, so a lost CAS never sends anything.
use super::{
    CasToken, ChatRecord, DiscoveryEdge,
    live::{self, Edges},
    tick::Observation,
};

pub const ATTEMPTS: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub enum Commit {
    Saved,
    Retry,
    Conflict,
}

/// Pure: a rejected CAS reloads and re-plans, up to ATTEMPTS; nothing is executed on a rejection.
pub fn commit_decision(saved: bool, attempt: usize) -> Commit {
    match (saved, attempt + 1 < ATTEMPTS) {
        (true, _) => Commit::Saved,
        (false, true) => Commit::Retry,
        (false, false) => Commit::Conflict,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Settled {
    /// The discovery flag is off: nothing is read or written.
    Disabled,
    /// Every CAS attempt lost a race; the next cron tick starts again from the stored record.
    Conflict,
    /// Saved; one result per executed Step, in order.
    Ran(Vec<Result<(), String>>),
}

/// Edge: `store` is the production WorkflowEdge (CAS on the chat record); `edges` performs Steps.
pub async fn run_once<'a, S, E, F>(
    enabled: bool,
    store: &S,
    edges: &E,
    profile: &str,
    chat: &str,
    now_ms: u64,
    observe: F,
) -> Result<Settled, S::Error>
where
    S: DiscoveryEdge,
    E: Edges,
    F: Fn(&ChatRecord) -> Observation<'a>,
{
    if !enabled {
        return Ok(Settled::Disabled);
    }
    for attempt in 0..ATTEMPTS {
        let (record, token): (ChatRecord, CasToken) = store.load(profile, chat)?;
        let observation = observe(&record);
        let (next, steps) = live::plan(record, observation, now_ms);
        let saved = store.compare_and_set(&next, token)?;
        match commit_decision(saved, attempt) {
            Commit::Saved => return Ok(Settled::Ran(live::execute(edges, &steps).await)),
            Commit::Retry => continue,
            Commit::Conflict => break,
        }
    }
    Ok(Settled::Conflict)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::ask_queue::Ask;
    use std::cell::{Cell, RefCell};

    #[test]
    fn autopilot_commit_decision_table() {
        let cases = [
            (true, 0, Commit::Saved),
            (true, ATTEMPTS - 1, Commit::Saved),
            (false, 0, Commit::Retry),
            (false, ATTEMPTS - 2, Commit::Retry),
            (false, ATTEMPTS - 1, Commit::Conflict),
        ];
        for (saved, attempt, expected) in cases {
            assert_eq!(commit_decision(saved, attempt), expected, "saved={saved} attempt={attempt}");
        }
    }

    /// In-memory store with the same CAS rule as the workflow edge: the expected revision
    /// must match the stored one, and the new record must be exactly one revision ahead.
    struct Memory {
        stored: RefCell<ChatRecord>,
        forced_conflicts: Cell<usize>,
        loads: Cell<usize>,
    }

    impl DiscoveryEdge for Memory {
        type Error = String;
        fn load(&self, profile: &str, chat: &str) -> Result<(ChatRecord, CasToken), String> {
            self.loads.set(self.loads.get() + 1);
            let record = self.stored.borrow().clone();
            assert_eq!((record.profile.as_str(), record.chat.as_str()), (profile, chat));
            let token = CasToken { revision: record.version, existed: true, lifetime: None };
            Ok((record, token))
        }
        fn compare_and_set(&self, record: &ChatRecord, expected: CasToken) -> Result<bool, String> {
            if self.forced_conflicts.get() > 0 {
                self.forced_conflicts.set(self.forced_conflicts.get() - 1);
                return Ok(false);
            }
            let mut stored = self.stored.borrow_mut();
            if expected.revision != stored.version || record.version != expected.revision + 1 {
                return Ok(false);
            }
            *stored = record.clone();
            Ok(true)
        }
        fn admit(&self, _: &crate::workflows::autopilot::Start) -> Result<String, String> {
            Err("not used".into())
        }
    }

    #[derive(Default)]
    struct Calls(RefCell<Vec<String>>);

    impl Edges for Calls {
        async fn enqueue(&self, ask: &Ask) -> Result<(), String> {
            self.0.borrow_mut().push(format!("enqueue:{}", ask.key));
            Ok(())
        }
        async fn deliver(&self, key: &str, _: &str) -> Result<(), String> {
            self.0.borrow_mut().push(format!("deliver:{key}"));
            Ok(())
        }
        async fn notify(&self, key: &str, _: &str) -> Result<(), String> {
            self.0.borrow_mut().push(format!("notify:{key}"));
            Ok(())
        }
        async fn callback(&self, key: &str, _: &str, _: &str) -> Result<(), String> {
            self.0.borrow_mut().push(format!("callback:{key}"));
            Ok(())
        }
        async fn stop(&self, run_key: &str, _: &str) -> Result<(), String> {
            self.0.borrow_mut().push(format!("stop:{run_key}"));
            Ok(())
        }
    }

    fn block<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
    }

    fn memory(forced_conflicts: usize) -> Memory {
        Memory {
            stored: RefCell::new(ChatRecord::new("maha", "chat-1")),
            forced_conflicts: Cell::new(forced_conflicts),
            loads: Cell::new(0),
        }
    }

    #[test]
    fn autopilot_run_once_is_inert_when_disabled() {
        let store = memory(0);
        let calls = Calls::default();
        let settled = block(run_once(false, &store, &calls, "maha", "chat-1", 0, |_| Observation::Missing));
        assert_eq!(settled, Ok(Settled::Disabled));
        assert_eq!(store.loads.get(), 0);
        assert!(calls.0.borrow().is_empty());
    }

    #[test]
    fn autopilot_run_once_saves_then_executes_with_no_steps_for_missing_observation() {
        let store = memory(0);
        let calls = Calls::default();
        let settled = block(run_once(true, &store, &calls, "maha", "chat-1", 0, |_| Observation::Missing));
        assert_eq!(settled, Ok(Settled::Ran(vec![])));
        assert_eq!(store.stored.borrow().version, 1);
        assert_eq!(store.loads.get(), 1);
    }

    #[test]
    fn autopilot_run_once_retries_lost_cas_then_succeeds_and_conflicts_after_limit() {
        let retried = memory(ATTEMPTS - 1);
        let calls = Calls::default();
        assert_eq!(block(run_once(true, &retried, &calls, "maha", "chat-1", 0, |_| Observation::Missing)), Ok(Settled::Ran(vec![])));
        assert_eq!(retried.loads.get(), ATTEMPTS);
        assert_eq!(retried.stored.borrow().version, 1);

        let blocked = memory(ATTEMPTS);
        assert_eq!(block(run_once(true, &blocked, &calls, "maha", "chat-1", 0, |_| Observation::Missing)), Ok(Settled::Conflict));
        assert_eq!(blocked.loads.get(), ATTEMPTS);
        assert_eq!(blocked.stored.borrow().version, 0);
        assert!(calls.0.borrow().is_empty());
    }
}
