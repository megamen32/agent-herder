//! Cron backoff kept between ticks in workflow state. `decode` is pure; the store is the only
//! I/O and writes one state entry through the same CAS-by-revision rule as the chat records.
use super::backoff::Backoff;
use crate::workflows::WorkflowRepository;
use std::io;

/// State key of the sweep backoff; the owning workflow name is passed in by the caller.
pub const BACKOFF_KEY: &str = "autopilot/cron-backoff";
const WRITER_A: &str = "autopilot-cron-a";
const WRITER_B: &str = "autopilot-cron-b";

/// Pure: a missing entry means the idle default; a stored value must decode exactly.
pub fn decode(stored: Option<&serde_json::Value>) -> Result<Backoff, String> {
    match stored {
        None => Ok(Backoff::default()),
        Some(value) => serde_json::from_value(value.clone()).map_err(|error| error.to_string()),
    }
}

/// Edge port for the backoff between ticks. Fakes implement it in tests.
pub trait BackoffStore {
    fn load(&self) -> io::Result<Backoff>;
    fn save(&self, state: Backoff) -> io::Result<()>;
}

/// Production store: one state entry of `workflow` in the workflow repository.
pub struct WorkflowBackoff<'a> {
    pub repository: &'a WorkflowRepository,
    pub workflow: &'a str,
}

impl BackoffStore for WorkflowBackoff<'_> {
    fn load(&self) -> io::Result<Backoff> {
        let file = self.repository.read()?;
        let stored = file
            .state
            .iter()
            .find(|state| state.workflow == self.workflow && state.key == BACKOFF_KEY);
        if stored.is_some_and(|state| state.secret) {
            return Err(io::Error::other("autopilot cron backoff state is secret"));
        }
        decode(stored.map(|state| &state.value)).map_err(io::Error::other)
    }

    fn save(&self, state: Backoff) -> io::Result<()> {
        let value = serde_json::to_value(state).map_err(io::Error::other)?;
        let _guard = self.repository.lock.lock().map_err(crate::workflows::lock_error)?;
        let _file_guard = self.repository.lock_file()?;
        let mut file = self.repository.read()?;
        let previous = file
            .state
            .iter()
            .find(|entry| entry.workflow == self.workflow && entry.key == BACKOFF_KEY);
        let current = previous.map_or(0, |entry| entry.revision);
        // A write without a receipt is a replay when the same writer key wrote last, so the
        // writer alternates between two keys, as the chat record CAS does.
        let writer = if previous.is_some_and(|entry| entry.last_writer_key == WRITER_A) { WRITER_B } else { WRITER_A };
        let (_, changed) = WorkflowRepository::apply_state_write(
            &mut file,
            self.workflow,
            BACKOFF_KEY,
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
    use serde_json::json;

    #[test]
    fn autopilot_cron_backoff_decode_table() {
        let idle = json!({"failures": 0, "until_ms": 0});
        let escalated = json!({"failures": 2, "until_ms": 5000});
        let cases: [(Option<serde_json::Value>, Result<Backoff, ()>); 4] = [
            (None, Ok(Backoff::default())),
            (Some(idle), Ok(Backoff::default())),
            (Some(escalated), Ok(Backoff { failures: 2, until_ms: 5000 })),
            (Some(json!("not a backoff")), Err(())),
        ];
        for (stored, expected) in cases {
            let decoded = decode(stored.as_ref());
            assert_eq!(decoded.map_err(|_| ()), expected, "{stored:?}");
        }
    }

    #[test]
    fn autopilot_cron_backoff_round_trips_through_workflow_state() {
        let directory = tempfile::tempdir().unwrap();
        let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
        let store = WorkflowBackoff { repository: &repository, workflow: "autopilot.discovery" };
        assert_eq!(store.load().unwrap(), Backoff::default());
        let escalated = Backoff { failures: 3, until_ms: 42_000 };
        store.save(escalated).unwrap();
        assert_eq!(store.load().unwrap(), escalated);
        store.save(Backoff::default()).unwrap();
        assert_eq!(store.load().unwrap(), Backoff::default());
    }
}
