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
