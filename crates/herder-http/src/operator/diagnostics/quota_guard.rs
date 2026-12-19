//! Codex quota guard: the policy file that the Codex adapter enforces is read
//! and written here in the same format (`{"version":1,"policy":{...}}`), and
//! the decision for a fresh quota reading is computed from it.
use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

pub(super) const FILE: &str = "codex-quota-guard.json";
const MAX_FILE_BYTES: u64 = 16_384;
const CONFLICT: &str = "quota_policy_conflict: reload settings before saving";
const LOCKED: &str = "quota_policy_conflict: another settings write is active";
const INVALID: &str = "Invalid Codex quota policy: enabled boolean, minRemainingPercent 0..100, onUnknown block|allow required";

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Policy {
    pub(super) enabled: bool,
    pub(super) min_remaining_percent: f64,
    pub(super) allow_unknown: bool,
}

#[derive(Debug, PartialEq)]
pub(super) struct Loaded {
    pub(super) policy: Policy,
    pub(super) revision: String,
}

#[derive(Debug, PartialEq)]
pub(super) struct Window {
    pub(super) name: String,
    pub(super) remaining: f64,
    pub(super) resets_at: Option<i64>,
}

#[derive(Debug, PartialEq)]
pub(super) struct Decision {
    pub(super) allowed: bool,
    pub(super) reason: &'static str,
    pub(super) windows: Vec<Window>,
    pub(super) checked_at_ms: i64,
}

#[derive(Debug, PartialEq)]
pub(super) enum SaveError {
    Conflict(&'static str),
    Failed(String),
}

pub(super) fn default_policy() -> Policy {
    Policy {
        enabled: true,
        min_remaining_percent: 20.0,
        allow_unknown: false,
    }
}

pub(super) fn policy_json(p: &Policy) -> Value {
    json!({
        "enabled": p.enabled,
        "minRemainingPercent": p.min_remaining_percent,
        "onUnknown": if p.allow_unknown { "allow" } else { "block" },
    })
}

/// Opaque concurrency token: the settings write must echo the revision it read.
pub(super) fn revision(p: &Policy) -> String {
    Sha256::digest(policy_json(p).to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub(super) fn validate_policy(v: &Value) -> Result<Policy, &'static str> {
    let fields_known = v
        .as_object()
        .ok_or(INVALID)?
        .keys()
        .all(|k| matches!(k.as_str(), "enabled" | "minRemainingPercent" | "onUnknown"));
    let enabled = v["enabled"].as_bool();
    let min = v["minRemainingPercent"]
        .as_f64()
        .filter(|m| (0.0..=100.0).contains(m));
    let unknown = v["onUnknown"]
        .as_str()
        .filter(|s| matches!(*s, "block" | "allow"));
    match (fields_known, enabled, min, unknown) {
        (true, Some(enabled), Some(min), Some(unknown)) => Ok(Policy {
            enabled,
            min_remaining_percent: min,
            allow_unknown: unknown == "allow",
        }),
        _ => Err(INVALID),
    }
}

/// The policy of a stored file; any other version or shape is not a policy.
pub(super) fn parse_file(raw: &Value) -> Option<Policy> {
    (raw["version"] == 1)
        .then(|| validate_policy(&raw["policy"]).ok())
        .flatten()
}

/// The body of a settings write: only `policy` and `revision` are known fields.
pub(super) fn parse_put(body: &Value) -> Result<(Policy, String), &'static str> {
    let fields = body.as_object().ok_or("invalid JSON body")?;
    if fields.keys().any(|k| k != "policy" && k != "revision") {
        return Err("Unknown quota settings field");
    }
    let policy = validate_policy(&body["policy"])?;
    Ok((policy, body["revision"].as_str().unwrap_or("").to_owned()))
}

pub(super) fn check_revision(current: &str, supplied: &str) -> Result<(), &'static str> {
    if !supplied.is_empty() && supplied == current {
        Ok(())
    } else {
        Err(CONFLICT)
    }
}

/// Writes from another site or another origin are refused before any parsing.
pub(super) fn write_refused(
    sec_fetch_site: Option<&str>,
    origin: Option<&str>,
    host: Option<&str>,
) -> Option<&'static str> {
    if sec_fetch_site == Some("cross-site") {
        return Some("cross-site settings write refused");
    }
    let origin = origin?;
    let Some(authority) = origin
        .split_once("://")
        .map(|(_, rest)| rest.split('/').next().unwrap_or(""))
    else {
        return Some("invalid origin");
    };
    (Some(authority) != host).then_some("origin mismatch")
}

/// Fresh readings only. A window below the reserve denies; unknown or expired
/// readings follow the operator's `onUnknown` rule.
pub(super) fn decide(p: &Policy, reading: &Value, now_ms: i64) -> Decision {
    let done = |allowed: bool, reason: &'static str, windows: Vec<Window>| Decision {
        allowed,
        reason,
        windows,
        checked_at_ms: now_ms,
    };
    if !p.enabled {
        return done(true, "disabled_by_operator", Vec::new());
    }
    if reading["state"] != "reported" {
        return done(p.allow_unknown, "quota_unknown", Vec::new());
    }
    if reading["allowed"] == false || reading["limit_reached"] == true {
        return done(false, "provider_denied", Vec::new());
    }
    let rows = reading["windows"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut windows = Vec::new();
    let mut invalid = false;
    let mut expired = false;
    for row in rows {
        match row["used_percent"]
            .as_f64()
            .filter(|u| (0.0..=100.0).contains(u))
        {
            None => invalid = true,
            Some(used) => {
                let resets_at = row["reset_at"].as_i64();
                expired |= resets_at.is_some_and(|r| r > 0 && r.saturating_mul(1000) <= now_ms);
                windows.push(Window {
                    name: row["window"].as_str().unwrap_or("window").to_owned(),
                    remaining: 100.0 - used,
                    resets_at,
                });
            }
        }
    }
    if windows
        .iter()
        .any(|w| w.remaining < p.min_remaining_percent)
    {
        return done(false, "below_reserve", windows);
    }
    if invalid || expired || windows.is_empty() {
        let reason = if expired {
            "quota_snapshot_expired"
        } else {
            "quota_unknown"
        };
        return done(p.allow_unknown, reason, windows);
    }
    done(true, "reserve_available", windows)
}

fn lowest(windows: &[Window]) -> Option<f64> {
    windows.iter().map(|w| w.remaining).reduce(f64::min)
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

pub(super) fn decision_json(d: &Decision) -> Value {
    json!({
        "allowed": d.allowed,
        "reason": d.reason,
        "remainingPercent": lowest(&d.windows),
        "checkedAt": iso(d.checked_at_ms),
        "windows": d.windows.iter().map(|w| json!({
            "name": w.name,
            "remainingPercent": w.remaining,
            "resetsAt": w.resets_at,
        })).collect::<Vec<_>>(),
    })
}

pub(super) fn view(loaded: &Loaded, decision: &Decision) -> Value {
    json!({
        "policy": policy_json(&loaded.policy),
        "revision": loaded.revision,
        "decision": decision_json(decision),
    })
}

/// The policy file cannot be read: the guard blocks, as the adapter does.
pub(super) fn unavailable_view(now_ms: i64) -> Value {
    let decision = Decision {
        allowed: false,
        reason: "quota_policy_unavailable",
        windows: Vec::new(),
        checked_at_ms: now_ms,
    };
    json!({
        "policy": policy_json(&default_policy()),
        "revision": "",
        "decision": decision_json(&decision),
    })
}

pub(super) fn file_text(p: &Policy) -> String {
    let body = json!({"version": 1, "policy": policy_json(p)});
    format!(
        "{}\n",
        serde_json::to_string_pretty(&body).unwrap_or_default()
    )
}

fn loaded(policy: Policy) -> Loaded {
    let revision = revision(&policy);
    Loaded { policy, revision }
}

/// The state directory of the autopilot, where the Codex adapter keeps the file.
pub(super) fn policy_dir(home: &Path) -> PathBuf {
    std::env::var("AGENT_HERDER_AUTOPILOT_STATE_DIR")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state/agent-herder/autopilot-live"))
}

/// `Ok(None)` when the file is absent; `Err` when it exists but is not a plain,
/// small file that parses.
fn read_file(path: &Path) -> Result<Option<Value>, ()> {
    match path.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Ok(m) if m.is_file() && m.len() <= MAX_FILE_BYTES => fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .map(Some)
            .ok_or(()),
        _ => Err(()),
    }
}

/// `None` when the stored policy is unreadable or invalid.
pub(super) fn load(dir: &Path) -> Option<Loaded> {
    let policy = match read_file(&dir.join(FILE)).ok()? {
        None => default_policy(),
        Some(raw) => parse_file(&raw)?,
    };
    Some(loaded(policy))
}

struct Unlock(PathBuf);

impl Drop for Unlock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let nanos = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp = path.with_extension(format!("tmp-{}-{nanos}", std::process::id()));
    let result: io::Result<()> = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(text.as_bytes())?;
        drop(file);
        fs::rename(&temp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Compare-and-set under a lock directory, the same protocol the TS guard used.
pub(super) fn save(dir: &Path, policy: &Policy, supplied: &str) -> Result<(), SaveError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|e| SaveError::Failed(e.to_string()))?;
    let lock = dir.join(format!("{FILE}.lock"));
    fs::create_dir(&lock).map_err(|_| SaveError::Conflict(LOCKED))?;
    let _unlock = Unlock(lock);
    let current =
        load(dir).ok_or_else(|| SaveError::Failed("quota policy file is unreadable".into()))?;
    check_revision(&current.revision, supplied).map_err(SaveError::Conflict)?;
    write_atomic(&dir.join(FILE), &file_text(policy)).map_err(|e| SaveError::Failed(e.to_string()))
}

fn error(msg: &str) -> Json<Value> {
    Json(json!({"error": msg}))
}

/// The current view: the stored policy and a fresh quota reading for it.
async fn current_view(home: &Path) -> (StatusCode, Json<Value>) {
    let now = chrono::Utc::now().timestamp_millis();
    let Some(stored) = load(&policy_dir(home)) else {
        return (StatusCode::OK, Json(unavailable_view(now)));
    };
    let reading = if stored.policy.enabled {
        super::codex_reading(home).await
    } else {
        Value::Null
    };
    let decision = decide(&stored.policy, &reading, now);
    (StatusCode::OK, Json(view(&stored, &decision)))
}

pub(super) async fn read(State(home): State<PathBuf>) -> (StatusCode, Json<Value>) {
    current_view(&home).await
}

pub(super) async fn write(
    State(home): State<PathBuf>,
    headers: HeaderMap,
    body: Bytes,
) -> (StatusCode, Json<Value>) {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    if let Some(msg) = write_refused(header("sec-fetch-site"), header("origin"), header("host")) {
        return (StatusCode::FORBIDDEN, error(msg));
    }
    let parsed = serde_json::from_slice::<Value>(&body)
        .map_err(|_| "invalid JSON body")
        .and_then(|v| parse_put(&v));
    let (policy, supplied) = match parsed {
        Ok(parsed) => parsed,
        Err(msg) => return (StatusCode::BAD_REQUEST, error(msg)),
    };
    let dir = policy_dir(&home);
    match tokio::task::spawn_blocking(move || save(&dir, &policy, &supplied)).await {
        Ok(Ok(())) => current_view(&home).await,
        Ok(Err(SaveError::Conflict(msg))) => (StatusCode::CONFLICT, error(msg)),
        Ok(Err(SaveError::Failed(msg))) => (StatusCode::BAD_REQUEST, error(&msg)),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, error("save_failed")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(enabled: bool, min: f64, allow: bool) -> Policy {
        Policy {
            enabled,
            min_remaining_percent: min,
            allow_unknown: allow,
        }
    }

    #[test]
    fn validate_policy_accepts_only_the_three_fields_in_range() {
        let cases = [
            (
                json!({"enabled":true,"minRemainingPercent":20,"onUnknown":"block"}),
                true,
            ),
            (
                json!({"enabled":false,"minRemainingPercent":0,"onUnknown":"allow"}),
                true,
            ),
            (
                json!({"enabled":true,"minRemainingPercent":100,"onUnknown":"block"}),
                true,
            ),
            (
                json!({"enabled":true,"minRemainingPercent":101,"onUnknown":"block"}),
                false,
            ),
            (
                json!({"enabled":true,"minRemainingPercent":-1,"onUnknown":"block"}),
                false,
            ),
            (
                json!({"enabled":"yes","minRemainingPercent":20,"onUnknown":"block"}),
                false,
            ),
            (
                json!({"enabled":true,"minRemainingPercent":20,"onUnknown":"ask"}),
                false,
            ),
            (json!({"enabled":true,"minRemainingPercent":20}), false),
            (
                json!({"enabled":true,"minRemainingPercent":20,"onUnknown":"block","x":1}),
                false,
            ),
            (json!("policy"), false),
        ];
        for (input, ok) in cases {
            assert_eq!(validate_policy(&input).is_ok(), ok, "{input}");
        }
        let parsed =
            validate_policy(&json!({"enabled":false,"minRemainingPercent":5,"onUnknown":"allow"}))
                .unwrap();
        assert_eq!(parsed, policy(false, 5.0, true));
    }

    #[test]
    fn parse_file_needs_version_one_and_a_valid_policy() {
        let good = json!({"version":1,"policy":{"enabled":true,"minRemainingPercent":20,"onUnknown":"block"}});
        assert_eq!(parse_file(&good), Some(default_policy()));
        let other_version = json!({"version":2,"policy":{"enabled":true,"minRemainingPercent":20,"onUnknown":"block"}});
        assert_eq!(parse_file(&other_version), None);
        assert_eq!(parse_file(&json!({"version":1})), None);
    }

    #[test]
    fn parse_put_rejects_unknown_fields_and_defaults_revision_to_empty() {
        let policy_json = json!({"enabled":true,"minRemainingPercent":30,"onUnknown":"allow"});
        assert_eq!(
            parse_put(&json!({"policy":policy_json,"revision":"abc"})),
            Ok((policy(true, 30.0, true), "abc".to_owned()))
        );
        assert_eq!(
            parse_put(&json!({"policy":policy_json})),
            Ok((policy(true, 30.0, true), String::new()))
        );
        assert_eq!(
            parse_put(&json!({"policy":policy_json,"extra":1})),
            Err("Unknown quota settings field")
        );
        assert_eq!(parse_put(&json!([])), Err("invalid JSON body"));
    }

    #[test]
    fn revision_is_stable_and_changes_with_the_policy() {
        let a = revision(&default_policy());
        assert_eq!(a, revision(&default_policy()));
        assert_eq!(a.len(), 64);
        assert_ne!(a, revision(&policy(true, 21.0, false)));
        assert_ne!(a, revision(&policy(true, 20.0, true)));
    }

    #[test]
    fn check_revision_needs_the_current_non_empty_token() {
        assert_eq!(check_revision("r1", "r1"), Ok(()));
        assert_eq!(check_revision("r1", "r2"), Err(CONFLICT));
        assert_eq!(check_revision("", ""), Err(CONFLICT));
        assert_eq!(check_revision("r1", ""), Err(CONFLICT));
    }

    #[test]
    fn write_refused_table() {
        let cases = [
            (
                Some("cross-site"),
                None,
                None,
                Some("cross-site settings write refused"),
            ),
            (Some("same-origin"), None, Some("h"), None),
            (None, Some("https://h"), Some("h"), None),
            (None, Some("http://h:8080"), Some("h:8080"), None),
            (
                None,
                Some("https://evil"),
                Some("h"),
                Some("origin mismatch"),
            ),
            (None, Some("https://h"), None, Some("origin mismatch")),
            (None, Some("null"), Some("h"), Some("invalid origin")),
            (None, None, None, None),
        ];
        for (site, origin, host, expected) in cases {
            assert_eq!(
                write_refused(site, origin, host),
                expected,
                "{site:?} {origin:?} {host:?}"
            );
        }
    }

    fn reading(state: &str, allowed: Value, windows: Value) -> Value {
        json!({"state": state, "allowed": allowed, "limit_reached": false, "windows": windows})
    }

    const NOW: i64 = 1_000_000;

    #[test]
    fn decide_table() {
        let fresh = |used: f64| json!([{"window":"primary_window","used_percent":used,"reset_at":2_000_000}]);
        let cases: Vec<(Policy, Value, &str, bool)> = vec![
            (
                policy(false, 20.0, false),
                Value::Null,
                "disabled_by_operator",
                true,
            ),
            (
                default_policy(),
                json!({"state":"unknown"}),
                "quota_unknown",
                false,
            ),
            (
                policy(true, 20.0, true),
                json!({"state":"unknown"}),
                "quota_unknown",
                true,
            ),
            (
                default_policy(),
                reading("reported", json!(false), fresh(10.0)),
                "provider_denied",
                false,
            ),
            (
                default_policy(),
                reading("reported", json!(true), fresh(90.0)),
                "below_reserve",
                false,
            ),
            (
                default_policy(),
                reading("reported", json!(true), fresh(70.0)),
                "reserve_available",
                true,
            ),
            (
                default_policy(),
                reading("reported", json!(true), fresh(81.0)),
                "below_reserve",
                false,
            ),
            (
                default_policy(),
                reading("reported", json!(true), fresh(80.0)),
                "reserve_available",
                true,
            ),
            (
                default_policy(),
                reading("reported", json!(true), json!([])),
                "quota_unknown",
                false,
            ),
            (
                default_policy(),
                reading(
                    "reported",
                    json!(true),
                    json!([{"window":"primary_window","used_percent":null}]),
                ),
                "quota_unknown",
                false,
            ),
            (
                policy(true, 20.0, true),
                reading(
                    "reported",
                    json!(true),
                    json!([{"window":"primary_window","used_percent":null}]),
                ),
                "quota_unknown",
                true,
            ),
            (
                default_policy(),
                reading(
                    "reported",
                    json!(true),
                    json!([{"window":"primary_window","used_percent":10,"reset_at":900}]),
                ),
                "quota_snapshot_expired",
                false,
            ),
        ];
        for (p, input, reason, allowed) in cases {
            let d = decide(&p, &input, NOW);
            assert_eq!((d.reason, d.allowed), (reason, allowed), "{input}");
            assert_eq!(d.checked_at_ms, NOW);
        }
    }

    #[test]
    fn decision_json_reports_lowest_window_and_null_without_windows() {
        let d = decide(
            &default_policy(),
            &reading(
                "reported",
                json!(true),
                json!([
                    {"window":"primary_window","used_percent":30,"reset_at":2_000_000},
                    {"window":"secondary_window","used_percent":45}
                ]),
            ),
            NOW,
        );
        let out = decision_json(&d);
        assert_eq!(out["allowed"], true);
        assert_eq!(out["remainingPercent"], 55.0);
        assert_eq!(out["windows"][0]["resetsAt"], 2_000_000);
        assert_eq!(out["windows"][1]["resetsAt"], Value::Null);
        let empty = decide(&default_policy(), &Value::Null, NOW);
        assert_eq!(decision_json(&empty)["remainingPercent"], Value::Null);
    }

    #[test]
    fn unavailable_view_blocks_with_empty_revision() {
        let out = unavailable_view(NOW);
        assert_eq!(out["revision"], "");
        assert_eq!(out["decision"]["allowed"], false);
        assert_eq!(out["decision"]["reason"], "quota_policy_unavailable");
        assert_eq!(out["policy"]["minRemainingPercent"], 20.0);
    }

    #[test]
    fn file_text_is_the_adapter_format() {
        let text = file_text(&policy(false, 15.0, true));
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back["version"], 1);
        assert_eq!(parse_file(&back), Some(policy(false, 15.0, true)));
    }

    #[test]
    fn save_round_trip_and_stale_revision_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let first = load(dir.path()).unwrap();
        assert_eq!(first.policy, default_policy());
        let next = policy(false, 35.0, true);
        assert_eq!(
            save(dir.path(), &next, "stale"),
            Err(SaveError::Conflict(CONFLICT))
        );
        assert_eq!(save(dir.path(), &next, &first.revision), Ok(()));
        let stored = load(dir.path()).unwrap();
        assert_eq!(stored.policy, next);
        assert_eq!(stored.revision, revision(&next));
        assert!(!dir.path().join(format!("{FILE}.lock")).exists());
    }
}
