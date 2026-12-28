//! Structured, secret-free record of the adapter backend chosen for a harness.
//! `backend_record` and `should_log` are pure decisions; `log_once` is the only
//! effect and runs once per harness per process start.
use super::Backend;
use serde_json::{Value, json};
use std::{collections::BTreeSet, sync::Mutex};

const KNOWN_HARNESSES: [&str; 11] = [
    "codex",
    "acp",
    "claude",
    "opencode",
    "hermes",
    "zcode",
    "qoder",
    "fast-agent",
    "chatgpt",
    "zai",
    "minimax-code",
];

static LOGGED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

/// Builds `{harness, requested, backend, reason}`. No paths, env values or
/// arguments enter the record; unknown harness names collapse to "unknown" so
/// arbitrary profile text is never written to the log.
pub fn backend_record(harness: &str, requested: Option<Backend>, rust_candidate: bool) -> Value {
    let (requested_kind, backend, reason) = decide(harness, requested, rust_candidate);
    json!({
        "harness": known_harness(harness),
        "requested": requested_kind,
        "backend": backend,
        "reason": reason,
    })
}

fn known_harness(harness: &str) -> &'static str {
    KNOWN_HARNESSES
        .iter()
        .copied()
        .find(|known| *known == harness)
        .unwrap_or("unknown")
}

/// Mirrors `Registry::resolve`: an explicit choice wins, a default Rust route
/// fails open to the existing route when no candidate exists.
fn decide(
    harness: &str,
    requested: Option<Backend>,
    rust_candidate: bool,
) -> (&'static str, &'static str, &'static str) {
    match requested {
        Some(Backend::Ts) => ("explicit", "ts", "explicit"),
        Some(Backend::Rust) if rust_candidate => ("explicit", "rust", "explicit"),
        Some(Backend::Rust) => ("explicit", "rust", "explicit_no_candidate"),
        None if matches!(harness, "chatgpt" | "zai") => ("default", "ts", "default_ts"),
        None if Backend::default_for(harness) == Backend::Rust && rust_candidate => {
            ("default", "rust", "default_rust")
        }
        None if Backend::default_for(harness) == Backend::Rust => {
            ("default", "ts", "fail_open_no_candidate")
        }
        None => ("default", "ts", "default_existing"),
    }
}

/// True only the first time a harness key is seen in this process.
pub fn should_log(seen: &BTreeSet<String>, harness: &str) -> bool {
    !seen.contains(harness)
}

/// Effect edge: writes the record once per harness per process start.
pub fn log_once(record: &Value) {
    let harness = record["harness"].as_str().unwrap_or("unknown");
    let mut seen = LOGGED.lock().unwrap_or_else(|e| e.into_inner());
    if should_log(&seen, harness) {
        seen.insert(harness.to_owned());
        crate::qlog!("adapter backend resolved: {record}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(v: &Value) -> (String, String, String, String) {
        let get = |k: &str| v[k].as_str().unwrap_or_default().to_owned();
        (
            get("harness"),
            get("requested"),
            get("backend"),
            get("reason"),
        )
    }

    fn s(a: &str, b: &str, c: &str, d: &str) -> (String, String, String, String) {
        (a.into(), b.into(), c.into(), d.into())
    }

    #[test]
    fn explicit_ts_is_explicit_regardless_of_candidate() {
        for candidate in [false, true] {
            assert_eq!(
                fields(&backend_record("codex", Some(Backend::Ts), candidate)),
                s("codex", "explicit", "ts", "explicit"),
                "candidate={candidate}"
            );
        }
    }

    #[test]
    fn default_rust_with_candidate_is_rust() {
        assert_eq!(
            fields(&backend_record("codex", None, true)),
            s("codex", "default", "rust", "default_rust")
        );
    }

    #[test]
    fn default_rust_without_candidate_fails_open_to_ts() {
        assert_eq!(
            fields(&backend_record("qoder", None, false)),
            s("qoder", "default", "ts", "fail_open_no_candidate")
        );
    }

    #[test]
    fn explicit_rust_without_candidate_is_reported_not_hidden() {
        assert_eq!(
            fields(&backend_record("claude", Some(Backend::Rust), false)),
            s("claude", "explicit", "rust", "explicit_no_candidate")
        );
    }

    #[test]
    fn browser_harnesses_default_to_ts_even_with_candidate() {
        for candidate in [false, true] {
            assert_eq!(
                fields(&backend_record("zai", None, candidate)),
                s("zai", "default", "ts", "default_ts"),
                "candidate={candidate}"
            );
        }
    }

    #[test]
    fn unknown_harness_name_is_redacted_and_record_has_only_four_keys() {
        let record = backend_record("/secret/path/token-123", None, false);
        assert_eq!(record["harness"], "unknown");
        assert_eq!(record.as_object().map(|o| o.len()), Some(4));
        assert!(!record.to_string().contains("secret"));
    }

    #[test]
    fn log_decision_is_true_only_for_unseen_harness() {
        let mut seen = BTreeSet::new();
        assert!(should_log(&seen, "codex"));
        seen.insert("codex".to_owned());
        assert!(!should_log(&seen, "codex"));
        assert!(should_log(&seen, "claude"));
    }
}
