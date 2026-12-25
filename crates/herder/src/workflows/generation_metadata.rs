//! Host-owned delivery counters survive snapshots; guest outputs are not counters.
use super::JobRecord;
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) type Generations = BTreeMap<String, u64>;
const INVALID: &str = "workflow_generation_invalid";

fn read(value: Option<&Value>) -> Result<Generations, &'static str> {
    match value {
        None | Some(Value::Null) => Ok(Generations::new()),
        Some(value) => serde_json::from_value(value.clone()).map_err(|_| INVALID),
    }
}

/// Only the *current* persisted host state can supply counters. A terminal
/// result is an arbitrary workflow return value, never an authority source.
pub(super) fn current(job: &JobRecord) -> Result<Generations, &'static str> {
    let mut generations = read(job.metadata.as_ref().and_then(|v| v.get("generations")))?;
    if !job.state.terminal()
        && let Some(result) = job.result.as_ref()
        && let Some(saved) = result.get("generations")
    {
        // A live counter is accepted only from a suspended host snapshot.
        if !result["source"].is_string()
            || !result["journal"].is_object()
            || !result["dispatch"].is_object()
        {
            return Err(INVALID);
        }
        for (key, generation) in read(Some(saved))? {
            let current = generations.entry(key).or_insert(0);
            *current = (*current).max(generation);
        }
    }
    Ok(generations)
}

pub(super) fn preserve(target: &mut Value, generations: &Generations) {
    if generations.is_empty() {
        if let Some(object) = target.as_object_mut() {
            object.remove("generations");
        }
    } else {
        target["generations"] = json!(generations);
    }
}

/// Called only for already-approved dropped dispatches by the existing resume
/// gate, before any stop operation. Never wrap or reset an existing counter.
pub(super) fn increment(generations: &mut Generations, key: &str) -> Result<(), &'static str> {
    let generation = generations.get(key).copied().unwrap_or(0);
    generations.insert(key.to_owned(), generation.checked_add(1).ok_or(INVALID)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::application::automation_jobs::JobState;

    fn fixture(state: JobState, metadata: Value, result: Value) -> JobRecord {
        JobRecord {
            id: "synthetic".into(),
            kind: "workflow".into(),
            request_key: "synthetic".into(),
            state,
            created_at_ms: 0,
            updated_at_ms: 0,
            owner_session_id: None,
            progress: 0,
            status_message: None,
            result: Some(result),
            metadata: Some(metadata),
            error: None,
        }
    }

    #[test]
    fn current_reads_only_validated_host_generation_authority() {
        let host = json!({"generations":{"shared":4,"metadata":2}});
        let valid_snapshot = json!({
            "source":"synthetic","journal":{},"dispatch":{},
            "generations":{"shared":6,"snapshot":3}
        });
        let lower_snapshot = json!({
            "source":"synthetic","journal":{},"dispatch":{},
            "generations":{"shared":1}
        });
        let expected_host = Generations::from([("shared".into(), 4), ("metadata".into(), 2)]);
        let expected_merged = Generations::from([
            ("shared".into(), 6),
            ("metadata".into(), 2),
            ("snapshot".into(), 3),
        ]);
        let cases = [
            (
                "empty",
                JobState::Waiting,
                json!({}),
                json!({}),
                Ok(Generations::new()),
            ),
            (
                "null",
                JobState::Running,
                json!({"generations":null}),
                json!({}),
                Ok(Generations::new()),
            ),
            (
                "merged",
                JobState::Waiting,
                host.clone(),
                valid_snapshot.clone(),
                Ok(expected_merged),
            ),
            (
                "snapshot only",
                JobState::Running,
                json!({}),
                valid_snapshot.clone(),
                Ok(Generations::from([
                    ("shared".into(), 6),
                    ("snapshot".into(), 3),
                ])),
            ),
            (
                "lower snapshot",
                JobState::Cancelling,
                host.clone(),
                lower_snapshot,
                Ok(expected_host.clone()),
            ),
            (
                "malformed metadata",
                JobState::Waiting,
                json!({"generations":{"shared":"4"}}),
                valid_snapshot.clone(),
                Err(INVALID),
            ),
            (
                "malformed terminal metadata",
                JobState::Completed,
                json!({"generations":[]}),
                valid_snapshot.clone(),
                Err(INVALID),
            ),
            (
                "malformed snapshot counter",
                JobState::Waiting,
                host.clone(),
                json!({"source":"synthetic","journal":{},"dispatch":{},"generations":{"shared":-1}}),
                Err(INVALID),
            ),
            (
                "missing source",
                JobState::Waiting,
                host.clone(),
                json!({"journal":{},"dispatch":{},"generations":{"shared":9}}),
                Err(INVALID),
            ),
            (
                "invalid journal",
                JobState::Waiting,
                host.clone(),
                json!({"source":"synthetic","journal":[],"dispatch":{},"generations":{"shared":9}}),
                Err(INVALID),
            ),
            (
                "invalid dispatch",
                JobState::Waiting,
                host.clone(),
                json!({"source":"synthetic","journal":{},"dispatch":null,"generations":{"shared":9}}),
                Err(INVALID),
            ),
        ];
        for (label, state, metadata, result, expected) in cases {
            assert_eq!(
                current(&fixture(state, metadata, result)),
                expected,
                "{label}"
            );
        }

        for state in [
            JobState::Completed,
            JobState::Failed,
            JobState::Cancelled,
            JobState::Interrupted,
        ] {
            for result in [
                valid_snapshot.clone(),
                json!({"generations":{"guest":999}}),
                json!({"generations":"malformed guest return"}),
            ] {
                let job = fixture(state.clone(), host.clone(), result);
                assert_eq!(current(&job), Ok(expected_host.clone()), "{state:?}");
            }
        }
    }

    #[test]
    fn preserve_replaces_or_removes_untrusted_counters_without_other_changes() {
        let trusted = Generations::from([("host".into(), 4)]);
        let cases = [
            (
                json!({"other":7,"generations":{"guest":999}}),
                trusted.clone(),
                json!({"other":7,"generations":{"host":4}}),
            ),
            (
                json!({"other":7}),
                trusted,
                json!({"other":7,"generations":{"host":4}}),
            ),
            (
                json!({"other":7,"generations":{"guest":999}}),
                Generations::new(),
                json!({"other":7}),
            ),
            (json!({"other":7}), Generations::new(), json!({"other":7})),
            (json!(null), Generations::new(), json!(null)),
        ];
        for (mut target, generations, expected) in cases {
            preserve(&mut target, &generations);
            assert_eq!(target, expected);
        }
    }

    #[test]
    fn increment_is_monotonic_and_cannot_wrap() {
        let mut generations = Generations::from([("existing".into(), 4)]);
        increment(&mut generations, "existing").unwrap();
        increment(&mut generations, "existing").unwrap();
        assert_eq!(generations["existing"], 6);
        generations.insert("full".into(), u64::MAX);
        let before = generations.clone();
        assert_eq!(increment(&mut generations, "full"), Err(INVALID));
        assert_eq!(generations, before);
    }

    #[test]
    fn malformed_counter_is_not_implicitly_zero() {
        assert!(read(Some(&json!({"one":"2"}))).is_err());
        assert!(read(Some(&json!({"one":-1}))).is_err());
        assert!(read(Some(&json!([]))).is_err());
    }
}
