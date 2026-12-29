//! Per-account pace kept between ticks in workflow state. `decode` is pure; the store is the only
//! I/O and writes one state entry per account through the same CAS-by-revision rule as the chat records.
use super::pace::Pace;
use crate::workflows::WorkflowRepository;
use std::io;

/// State key prefix of one account's pace; the account profile is appended.
pub const PACE_KEY_PREFIX: &str = "autopilot/pace/";
const WRITER_A: &str = "autopilot-cron-a";
const WRITER_B: &str = "autopilot-cron-b";

/// Pure: the state key of one account's pace.
pub fn key(profile: &str) -> String {
    format!("{PACE_KEY_PREFIX}{profile}")
}

/// Pure: a missing entry means the idle default; a stored value must decode exactly.
pub fn decode(stored: Option<&serde_json::Value>) -> Result<Pace, String> {
    match stored {
        None => Ok(Pace::default()),
        Some(value) => serde_json::from_value(value.clone()).map_err(|error| error.to_string()),
    }
}

/// Edge port for the pace of each account between ticks. Fakes implement it in tests.
pub trait PaceStore {
    fn load(&self, profile: &str) -> io::Result<Pace>;
    fn save(&self, profile: &str, pace: &Pace) -> io::Result<()>;
}

/// Production store: one state entry per account of `workflow` in the workflow repository.
pub struct WorkflowPace<'a> {
    pub repository: &'a WorkflowRepository,
    pub workflow: &'a str,
}

impl PaceStore for WorkflowPace<'_> {
    fn load(&self, profile: &str) -> io::Result<Pace> {
        let file = self.repository.read()?;
        let state_key = key(profile);
        let stored = file
            .state
            .iter()
            .find(|state| state.workflow == self.workflow && state.key == state_key);
        if stored.is_some_and(|state| state.secret) {
            return Err(io::Error::other("autopilot read pace state is secret"));
        }
        decode(stored.map(|state| &state.value)).map_err(io::Error::other)
    }

    fn save(&self, profile: &str, pace: &Pace) -> io::Result<()> {
        let value = serde_json::to_value(pace).map_err(io::Error::other)?;
        let state_key = key(profile);
        let _guard = self.repository.lock.lock().map_err(crate::workflows::lock_error)?;
        let _file_guard = self.repository.lock_file()?;
        let mut file = self.repository.read_to_change()?;
        let previous = file
            .state
            .iter()
            .find(|entry| entry.workflow == self.workflow && entry.key == state_key);
        let current = previous.map_or(0, |entry| entry.revision);
        // A write without a receipt is a replay when the same writer key wrote last, so the
        // writer alternates between two keys, as the chat record CAS does.
        let writer = if previous.is_some_and(|entry| entry.last_writer_key == WRITER_A) { WRITER_B } else { WRITER_A };
        let (_, changed) = WorkflowRepository::apply_state_write(
            &mut file,
            self.workflow,
            &state_key,
            value,
            false,
            None,
            Some(current),
            None,
            writer,
            None,
            false,
        )?;
        if changed {
            self.repository.write(&file)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::backoff::Backoff;
    use crate::workflows::autopilot::pace::FailureNote;
    use serde_json::json;
    use std::collections::BTreeMap;

    #[test]
    fn autopilot_cron_pace_decode_table() {
        let idle = json!({"backoff": {"failures": 0, "until_ms": 0}});
        let escalated = json!({"backoff": {"failures": 2, "until_ms": 5000}, "last_read_ms": {"a": 4000}});
        let noted = json!({
            "backoff": {"failures": 2, "until_ms": 5000},
            "last_read_ms": {"a": 4000},
            "last_failure": {"reason": "Transport: read timed out after 60 s", "at_ms": 4500, "chats": 2}
        });
        let cases: [(Option<serde_json::Value>, Result<Pace, ()>); 5] = [
            (None, Ok(Pace::default())),
            (Some(idle), Ok(Pace::default())),
            (
                Some(escalated),
                Ok(Pace {
                    backoff: Backoff { failures: 2, until_ms: 5000 },
                    last_read_ms: BTreeMap::from([("a".to_owned(), 4000)]),
                    last_failed_ms: BTreeMap::new(),
                    last_failure: None,
                }),
            ),
            (
                Some(noted),
                Ok(Pace {
                    backoff: Backoff { failures: 2, until_ms: 5000 },
                    last_read_ms: BTreeMap::from([("a".to_owned(), 4000)]),
                    last_failed_ms: BTreeMap::new(),
                    last_failure: Some(FailureNote { reason: "Transport: read timed out after 60 s".into(), at_ms: 4500, chats: 2 }),
                }),
            ),
            (Some(json!("not a pace")), Err(())),
        ];
        for (stored, expected) in cases {
            let decoded = decode(stored.as_ref());
            assert_eq!(decoded.map_err(|_| ()), expected, "{stored:?}");
        }
    }

    #[test]
    fn autopilot_cron_pace_keys_are_per_account() {
        assert_ne!(key("maha"), key("other"));
        assert_eq!(key("maha"), "autopilot/pace/maha");
    }

    #[test]
    fn autopilot_cron_pace_round_trips_per_account_through_workflow_state() {
        let directory = tempfile::tempdir().unwrap();
        let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let store = WorkflowPace { repository: &repository, workflow: "autopilot.discovery" };
        assert_eq!(store.load("maha").unwrap(), Pace::default());
        let escalated = Pace {
            backoff: Backoff { failures: 3, until_ms: 42_000 },
            last_read_ms: BTreeMap::from([("chat-1".to_owned(), 41_000)]),
            last_failed_ms: BTreeMap::new(),
            last_failure: None,
        };
        store.save("maha", &escalated).unwrap();
        assert_eq!(store.load("maha").unwrap(), escalated);
        assert_eq!(store.load("other").unwrap(), Pace::default(), "accounts do not share a pace");
        store.save("maha", &Pace::default()).unwrap();
        assert_eq!(store.load("maha").unwrap(), Pace::default());
    }
}
