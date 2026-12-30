//! Every wake makes a model read its context again, at full price once its
//! prompt cache has gone cold. So only a breakage and a question start a turn
//! (`channel::can_wait`). Every other letter goes with the next one of those,
//! into a turn that runs anyway, or at the latest after `max_wait_minutes`, so
//! no letter waits forever. A question to a cold chat may be tried by a free
//! model first (`first_answer`).
//!
//! How long a cache lives differs by model, so it is a setting: the `mail`
//! section of the runtime settings document. Only `load` touches the disk.

use super::channel::Waits;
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

/// Herder's letters about items wait this long after the first of them for
/// the others (`channel::gather`), unless `gather_minutes` says otherwise.
pub const GATHER_MINUTES: i64 = 10;
/// A held wake of gathered letters is looked at again this soon, so that it
/// goes close to the end of its wait.
pub const GATHER_RECHECK_MS: i64 = MINUTE_MS;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cooling {
    /// (part of a model id in lower case, minutes); 0 means it never goes cold.
    minutes: Vec<(String, i64)>,
    max_wait_ms: i64,
    gather_ms: i64,
}

impl Default for Cooling {
    fn default() -> Self {
        Self {
            minutes: vec![(ANY.to_owned(), COOLING_MINUTES)],
            max_wait_ms: MAX_WAIT_MINUTES * MINUTE_MS,
            gather_ms: GATHER_MINUTES * MINUTE_MS,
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
    if let Some(value) = section.get("gather_minutes")
        && let Some(given) = minutes("gather_minutes", value)
    {
        cooling.gather_ms = given.saturating_mul(MINUTE_MS);
    }
    (cooling, warnings)
}

impl Cooling {
    /// The longest entry that is part of the model id wins. `None`: never cold.
    pub(super) fn after_ms(&self, model: &str) -> Option<i64> {
        let model = model.to_lowercase();
        let named = self.minutes.iter().filter(|(name, _)| model.contains(name.as_str()));
        let any = || self.minutes.iter().find(|(name, _)| name == ANY);
        let (_, minutes) = named.max_by_key(|(name, _)| name.len()).or_else(any)?;
        (*minutes > 0).then(|| minutes.saturating_mul(MINUTE_MS))
    }

    /// Whether letters that can wait stay for now. `status` is the answer of
    /// `session_status`. News goes only into a turn that runs anyway; other
    /// letters go unless the chat has surely gone cold.
    pub fn holds(&self, status: Option<&Value>, waits: Waits, now_ms: i64) -> bool {
        if now_ms.saturating_sub(waits.since_ms) >= self.max_wait_ms {
            return false;
        }
        let gathered = |since: i64| now_ms.saturating_sub(since) >= self.gather_ms;
        if waits.gathered_ms.is_some_and(gathered) {
            return false;
        }
        if waits.news {
            return !status.is_some_and(is_running);
        }
        status.is_some_and(|status| self.is_cold(status, now_ms))
    }

    fn is_cold(&self, status: &Value, now_ms: i64) -> bool {
        let last = activity_ms(&status["lastActivityAt"]).and_then(|at| i64::try_from(at).ok());
        let cools = self.after_ms(status["model"].as_str().unwrap_or_default());
        is_quiet(status) && last.zip(cools).is_some_and(|(last, cools)| now_ms.saturating_sub(last) >= cools)
    }
}

/// `Cooling::holds` when the settings may be unreadable (`None`): then news
/// stays by the defaults and every other letter goes.
pub fn stays(cooling: Option<Cooling>, status: Option<&Value>, waits: Waits, now_ms: i64) -> bool {
    (waits.news || cooling.is_some()) && cooling.unwrap_or_default().holds(status, waits, now_ms)
}

/// When to ask again about a wake that stays.
pub fn recheck_ms(waits: &Waits) -> i64 {
    if waits.gathered_ms.is_some() { GATHER_RECHECK_MS } else { RECHECK_MS }
}

/// Surely in a turn now.
fn is_running(status: &Value) -> bool {
    status["status_authoritative"] != false && status["status"] == "running"
}

/// Surely in no turn now; an unknown state is not that.
pub fn is_quiet(status: &Value) -> bool {
    let quiet = ["idle", "stopped", "completed", "done", "failed", "error", "interrupted", "cancelled"];
    status["status_authoritative"] != false && status["status"].as_str().is_some_and(|state| quiet.contains(&state))
}

/// The settings as they are now, so a change needs no restart. Without a
/// document the defaults; `None`: it cannot be read.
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
pub fn settings() -> Option<Value> {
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

    fn plans(since_ms: i64) -> Waits {
        Waits { since_ms, news: false, gathered_ms: None }
    }

    /// The owner, 27.12: a report wakes nobody.
    #[test]
    fn news_goes_only_into_a_running_turn() {
        let cooling = Cooling::default();
        let news = |since_ms| Waits { since_ms, news: true, gathered_ms: None };
        let of = |state: &str| json!({"status": state, "lastActivityAt": NOW});
        let doubtful = json!({"status": "running", "status_authoritative": false});
        for status in [Some(of("idle")), Some(of("unknown")), Some(doubtful), None] {
            assert!(cooling.holds(status.as_ref(), news(NOW), NOW), "{status:?}");
            assert!(!cooling.holds(status.as_ref(), news(NOW - 360 * MINUTE_MS), NOW), "no letter waits forever");
        }
        assert!(!cooling.holds(Some(&of("running")), news(NOW), NOW));
    }

    #[test]
    fn unreadable_settings_hold_only_news() {
        let cold = status(json!("m"), 600);
        // (settings, news, stays)
        for (cooling, news, held) in [
            (None, true, true),
            (None, false, false),
            (Some(Cooling::default()), true, true),
            (Some(Cooling::default()), false, true),
        ] {
            assert_eq!(stays(cooling.clone(), Some(&cold), Waits { since_ms: NOW, news, gathered_ms: None }, NOW), held, "{cooling:?} {news}");
        }
        assert!(!stays(None, Some(&cold), Waits { since_ms: NOW - 360 * MINUTE_MS, news: true, gathered_ms: None }, NOW));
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
            assert_eq!(cooling.holds(Some(&status(model.clone(), idle)), plans(NOW), NOW), held, "{model} {idle}");
        }
    }

    #[test]
    fn a_letter_never_waits_forever_or_on_a_guess() {
        let cooling = Cooling::default();
        let cold = status(json!("m"), 600);
        let written = |minutes| NOW - minutes * MINUTE_MS;
        assert!(cooling.holds(Some(&cold), plans(written(359)), NOW));
        assert!(!cooling.holds(Some(&cold), plans(written(360)), NOW), "the longest wait is over");
        let mut running = cold.clone();
        running["status"] = json!("running");
        assert!(!cooling.holds(Some(&running), plans(NOW), NOW), "it works, so its cache is warm");
        let mut unsure = cold.clone();
        unsure["status_authoritative"] = json!(false);
        let mut strange = cold.clone();
        strange["status"] = json!("unknown");
        for unknown in [unsure, strange, Value::Null, json!({"status":"idle"}), json!({"status":"idle","lastActivityAt":"?"})] {
            assert!(!cooling.holds(Some(&unknown), plans(NOW), NOW), "{unknown}");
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
            cooling.holds(Some(&status(json!(model), idle)), plans(NOW - waited * MINUTE_MS), NOW)
        };
        assert!(holds("large", 5, 0) && !holds("large", 4, 0));
        assert!(!holds("free-2", 100_000, 0), "0 never cools");
        assert!(!holds("large", 60, 10));
        assert_eq!(parse(&Value::Null), (Cooling::default(), vec![]));
        assert_eq!(parse(&json!("text")).0, Cooling::default());
    }
}

#[cfg(test)]
#[path = "mailbox_gather_tests.rs"]
mod gather_tests;
