//! Letters that can wait do not wake a chat whose prompt cache has gone cold:
//! such a wake makes the model read its whole context again at full price. They
//! go with the next letter that cannot wait, when the chat is active again, or
//! at the latest after `max_wait_minutes`, so no letter waits forever.
//!
//! How long a cache lives differs by model, so it is a setting: the `mail`
//! section of the runtime settings document. Only `load` touches the disk.

use crate::{application::session_children::activity_ms, workflows::autopilot::settings as document};
use serde_json::Value;

/// Key of this section inside the runtime settings document.
pub const SECTION: &str = "mail";
/// The entry of `cooling_minutes` for every model that no other entry names.
const ANY: &str = "*";
const MINUTE_MS: i64 = 60_000;
const MAX_WAIT_MINUTES: i64 = 6 * 60;

/// An observation that was not in favour of waking is made again after this.
/// A little under the time between two full scans, so that each may ask once.
pub const RECHECK_MS: i64 = 9 * MINUTE_MS;

/// Minutes a prompt cache lives after the last turn, unless the settings name
/// the model.
const COOLING_MINUTES: i64 = 60;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cooling {
    /// (part of a model id in lower case, minutes); 0 means it never goes cold.
    minutes: Vec<(String, i64)>,
    max_wait_ms: i64,
}

impl Default for Cooling {
    fn default() -> Self {
        Self {
            minutes: vec![(ANY.to_owned(), COOLING_MINUTES)],
            max_wait_ms: MAX_WAIT_MINUTES * MINUTE_MS,
        }
    }
}

/// `section` over the defaults, and a line for every value that was no number
/// of minutes. A broken setting never stops the mail.
pub fn parse(section: &Value) -> (Cooling, Vec<String>) {
    let mut cooling = Cooling::default();
    let mut warnings = Vec::new();
    let mut minutes = |name: &str, value: &Value| {
        let given = value.as_u64().and_then(|minutes| i64::try_from(minutes).ok());
        if given.is_none() {
            warnings.push(format!("{SECTION}.{name} must be a number of minutes; the default stays"));
        }
        given
    };
    for (name, value) in section["cooling_minutes"].as_object().into_iter().flatten() {
        if let Some(given) = minutes(&format!("cooling_minutes.{name}"), value) {
            let name = name.to_lowercase();
            cooling.minutes.retain(|(known, _)| *known != name);
            cooling.minutes.push((name, given));
        }
    }
    if let Some(value) = section.get("max_wait_minutes")
        && let Some(given) = minutes("max_wait_minutes", value)
    {
        cooling.max_wait_ms = given.saturating_mul(MINUTE_MS);
    }
    (cooling, warnings)
}

impl Cooling {
    /// The longest entry that is part of the model id wins. `None`: never cold.
    fn after_ms(&self, model: &str) -> Option<i64> {
        let model = model.to_lowercase();
        let named = self.minutes.iter().filter(|(name, _)| model.contains(name.as_str()));
        let any = || self.minutes.iter().find(|(name, _)| name == ANY);
        let (_, minutes) = named.max_by_key(|(name, _)| name.len()).or_else(any)?;
        (*minutes > 0).then(|| minutes.saturating_mul(MINUTE_MS))
    }

    /// Whether letters that can wait, the oldest written at `since_ms`, stay
    /// for now. `status` is the answer of `session_status`; without a clear
    /// state and last activity in it the letters go.
    pub fn holds(&self, status: &Value, since_ms: i64, now_ms: i64) -> bool {
        if now_ms.saturating_sub(since_ms) >= self.max_wait_ms || !is_quiet(status) {
            return false;
        }
        let last = activity_ms(&status["lastActivityAt"]).and_then(|at| i64::try_from(at).ok());
        let cools = self.after_ms(status["model"].as_str().unwrap_or_default());
        last.zip(cools).is_some_and(|(last, cools)| now_ms.saturating_sub(last) >= cools)
    }
}

/// Surely in no turn now; an unknown state is not that.
pub(super) fn is_quiet(status: &Value) -> bool {
    let quiet = ["idle", "stopped", "completed", "done", "failed", "error", "interrupted", "cancelled"];
    status["status_authoritative"] != false && status["status"].as_str().is_some_and(|state| quiet.contains(&state))
}

/// The settings as they are now, so a change needs no restart. Without a
/// document the defaults; an unreadable one says nothing, so nothing is held.
pub fn load() -> Option<Cooling> {
    document::document_path().map_or_else(|| Some(Cooling::default()), |path| read(&path))
}

fn read(path: &std::path::Path) -> Option<Cooling> {
    let (cooling, warnings) = parse(&section(path)?);
    warnings.into_iter().for_each(crate::application::log_queue::line);
    Some(cooling)
}

fn section(path: &std::path::Path) -> Option<Value> {
    let say = |error: &std::io::Error| crate::application::log_queue::line(format!("mail settings unreadable: {error}"));
    document::read_section(path, SECTION).inspect_err(say).ok()
}

/// The whole section, for the settings that others own.
pub(super) fn settings() -> Option<Value> {
    section(&document::document_path()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_798_206_298_705;

    fn status(model: Value, idle_minutes: i64) -> Value {
        json!({"status": "idle", "model": model, "lastActivityAt": NOW - idle_minutes * MINUTE_MS})
    }

    #[test]
    fn each_model_cools_in_its_own_time() {
        let (cooling, _) = parse(&json!({"cooling_minutes": {"small": 30, "Small-Fast": 180}}));
        // (model, minutes, held)
        for (model, idle, held) in [
            (json!("large-5[1m]"), 59, false),
            (json!("large-5[1m]"), 60, true),
            (Value::Null, 60, true),
            (json!("SMALL-2"), 29, false),
            (json!("small-2"), 30, true),
            (json!("small-fast-2"), 179, false),
            (json!("small-fast-2"), 180, true),
        ] {
            assert_eq!(cooling.holds(&status(model.clone(), idle), NOW, NOW), held, "{model} {idle}");
        }
    }

    #[test]
    fn a_letter_never_waits_forever_or_on_a_guess() {
        let cooling = Cooling::default();
        let cold = status(json!("m"), 600);
        let written = |minutes| NOW - minutes * MINUTE_MS;
        assert!(cooling.holds(&cold, written(359), NOW));
        assert!(!cooling.holds(&cold, written(360), NOW), "the longest wait is over");
        let mut running = cold.clone();
        running["status"] = json!("running");
        assert!(!cooling.holds(&running, NOW, NOW), "it works, so its cache is warm");
        let mut unsure = cold.clone();
        unsure["status_authoritative"] = json!(false);
        let mut strange = cold.clone();
        strange["status"] = json!("unknown");
        for unknown in [unsure, strange, Value::Null, json!({"status":"idle"}), json!({"status":"idle","lastActivityAt":"?"})] {
            assert!(!cooling.holds(&unknown, NOW, NOW), "{unknown}");
        }
    }

    #[test]
    fn a_broken_document_holds_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(read(&path), Some(Cooling::default()), "no document yet");
        std::fs::write(&path, "{").unwrap();
        assert_eq!(read(&path), None);
        std::fs::write(&path, r#"{"mail":{"max_wait_minutes":1}}"#).unwrap();
        assert_eq!(read(&path).unwrap().max_wait_ms, MINUTE_MS);
    }

    #[test]
    fn settings_name_models_and_the_longest_wait() {
        let (cooling, warnings) = parse(&json!({
            "cooling_minutes": {"*": 5, "free": 0, "large": "long"},
            "max_wait_minutes": 10,
        }));
        assert_eq!(warnings, ["mail.cooling_minutes.large must be a number of minutes; the default stays"]);
        let holds = |model: &str, idle, waited: i64| {
            cooling.holds(&status(json!(model), idle), NOW - waited * MINUTE_MS, NOW)
        };
        assert!(holds("large", 5, 0) && !holds("large", 4, 0));
        assert!(!holds("free-2", 100_000, 0), "0 never cools");
        assert!(!holds("large", 60, 10));
        assert_eq!(parse(&Value::Null), (Cooling::default(), vec![]));
        assert_eq!(parse(&json!("text")).0, Cooling::default());
    }
}
