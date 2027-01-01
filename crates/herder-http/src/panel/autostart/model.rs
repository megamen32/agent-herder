//! Pure model of the session autostart settings: the `session-autostart.json`
//! document (version 8) that the Rust recovery reads, the edits and views the
//! `/api/session-autostart` endpoints make of it, and the request parsing.
//! No I/O, clock or environment reads: callers pass those in.
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use herder::domain::recovery::{DEFAULT_RECOVER_WITHIN_MINUTES, MAX_RECOVER_WITHIN_MINUTES};
use serde_json::{Map, Value, json};
mod edit;
#[cfg(test)]
mod tests;
mod view;

pub use edit::*;
pub use view::*;
/// Harnesses the autostart settings cover (the old TS store's list).
const HARNESSES: [&str; 9] = [
    "codex",
    "opencode",
    "claude",
    "qoder",
    "hermes",
    "zcode",
    "fast-agent",
    "chatgpt",
    "zai",
];
const MAX_TEXT: usize = 1_024;
const MAX_MODEL: usize = 256;
const MAX_EVIDENCE_MESSAGES: u64 = 200;
const MAX_INVENTORY_HOURS: u64 = 24 * 90;
/// Fields that select the runtime form of `PUT /api/session-autostart`.
const RUNTIME_KEYS: [&str; 12] = [
    "pinActiveSessions",
    "rolloverExpiredCache",
    "movePinnedOnRollover",
    "inventoryWindowHours",
    "evidenceMessageCount",
    "watchdogEnabled",
    "watchdogIntervalSeconds",
    "stalledTurnMinutes",
    "judgeModel",
    "autopilotJudgeModel",
    "recoverOnFailure",
    "recoverOnDisconnect",
];
const RUNTIME_REQUIRED: &str = "all autocontinue runtime settings are required";
const HARNESS_REQUIRED: &str = "enabled or waitForQuota is required";
const SESSION_REQUIRED: &str = "enabled or waitForQuota and cwd are required";
const CODEX_ORIGINAL_ONLY: &str = "Codex supports original-model quota waiting only";
const UNSUPPORTED_HARNESS: &str = "unsupported unfinished-session harness";
/// A rejected request (400) or a settings file that cannot be read or written (503).
#[derive(Debug, PartialEq)]
pub enum Failure {
    Invalid(String),
    Unavailable,
}
/// Environment lookup, passed in so that the defaults stay pure.
pub type Env<'a> = &'a dyn Fn(&str) -> Option<String>;
/// The settings document. Unknown sections survive a read-modify-write.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct File {
    pub version: u8,
    pub enabled: bool,
    pub wait_for_quota: bool,
    pub fallback_for_quota: bool,
    pub pin_active_sessions: bool,
    pub rollover_expired_cache: bool,
    pub move_pinned_on_rollover: bool,
    pub inventory_window_hours: u64,
    pub evidence_message_count: u64,
    pub recover_on_failure: bool,
    pub recover_on_disconnect: bool,
    pub recover_within_minutes: u64,
    /// Old work stays excluded when the live window is widened.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_not_before_ms: Option<u64>,
    pub watchdog_enabled: bool,
    pub watchdog_interval_seconds: u64,
    pub stalled_turn_minutes: u64,
    pub judge_model: String,
    pub autopilot_judge_model: String,
    pub harnesses: Vec<HarnessRow>,
    pub sessions: Vec<SessionRow>,
    pub wait_for_quota_harnesses: Vec<QuotaHarnessRow>,
    pub wait_for_quota_sessions: Vec<QuotaSessionRow>,
    #[serde(flatten)]
    pub other: Map<String, Value>,
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct HarnessRow {
    pub harness: String,
    pub enabled: bool,
    pub updated_at: String,
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SessionRow {
    pub harness: String,
    pub session_id: String,
    pub cwd: String,
    pub enabled: bool,
    pub updated_at: String,
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaHarnessRow {
    pub harness: String,
    pub wait_for_quota: bool,
    pub fallback_for_quota: bool,
    pub updated_at: String,
}
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QuotaSessionRow {
    pub harness: String,
    pub session_id: String,
    pub cwd: String,
    pub wait_for_quota: bool,
    pub fallback_for_quota: bool,
    pub updated_at: String,
}
/// A harness or session target, validated and with its cwd normalized.
#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub harness: &'static str,
    pub session_id: String,
    pub cwd: String,
}
/// The per-scope edit a harness or session `PUT` asks for. `wait` is `Some(None)`
/// when `waitForQuota` is null, which clears the override.
#[derive(Debug, Default, PartialEq)]
pub struct Change {
    pub enabled: Option<bool>,
    pub wait: Option<Option<bool>>,
    pub fallback: Option<bool>,
}
#[derive(Debug, PartialEq)]
pub struct GlobalOptions {
    pub enabled: Option<bool>,
    pub wait_for_quota: Option<bool>,
    pub fallback_for_quota: Option<bool>,
    pub recover_within_minutes: Option<u64>,
}
#[derive(Debug, PartialEq)]
pub struct Runtime {
    pub enabled: bool,
    pub wait_for_quota: Option<bool>,
    pub fallback_for_quota: Option<bool>,
    pub pin_active_sessions: bool,
    pub rollover_expired_cache: bool,
    pub move_pinned_on_rollover: bool,
    pub inventory_window_hours: u64,
    pub evidence_message_count: u64,
    pub recover_on_failure: Option<bool>,
    pub recover_on_disconnect: Option<bool>,
    pub recover_within_minutes: Option<u64>,
    pub watchdog_enabled: bool,
    pub watchdog_interval_seconds: u64,
    pub stalled_turn_minutes: u64,
    pub judge_model: String,
    pub autopilot_judge_model: String,
}
#[derive(Debug, PartialEq)]
pub enum GlobalPut {
    Options(GlobalOptions),
    Runtime(Box<Runtime>),
}
/// The file as the environment would default it when no file exists yet.
pub fn defaults(env: Env) -> File {
    let on_unless_false = |key: &str| env(key).as_deref() != Some("false");
    let number = |key: &str, fallback: u64| {
        env(key)
            .and_then(|value| value.trim().parse().ok())
            .unwrap_or(fallback)
    };
    let text = |key: &str, fallback: &str| {
        env(key)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| fallback.to_owned())
    };
    File {
        version: 8,
        enabled: on_unless_false("AGENT_HERDER_UNFINISHED_AUTOSTART"),
        wait_for_quota: false,
        fallback_for_quota: false,
        pin_active_sessions: on_unless_false("AGENT_HERDER_UNFINISHED_PIN_ACTIVE_SESSIONS"),
        rollover_expired_cache: false,
        move_pinned_on_rollover: false,
        inventory_window_hours: number("AGENT_HERDER_UNFINISHED_INVENTORY_HOURS", 48),
        evidence_message_count: number("AGENT_HERDER_UNFINISHED_EVIDENCE_MESSAGES", 200),
        recover_on_failure: on_unless_false("AGENT_HERDER_UNFINISHED_RECOVER_ON_FAILURE"),
        recover_on_disconnect: on_unless_false("AGENT_HERDER_UNFINISHED_RECOVER_ON_DISCONNECT"),
        recover_within_minutes: number(
            "AGENT_HERDER_UNFINISHED_RECOVER_WITHIN_MINUTES",
            DEFAULT_RECOVER_WITHIN_MINUTES,
        ),
        recovery_not_before_ms: None,
        watchdog_enabled: env("AGENT_HERDER_UNFINISHED_WATCHDOG").as_deref() == Some("true"),
        watchdog_interval_seconds: number("AGENT_HERDER_UNFINISHED_WATCHDOG_INTERVAL_SECONDS", 10),
        stalled_turn_minutes: number("AGENT_HERDER_UNFINISHED_STALLED_TURN_MINUTES", 2),
        judge_model: text("AGENT_HERDER_UNFINISHED_JUDGE_MODEL", "MiniMax-M3.1-Flash"),
        autopilot_judge_model: text("AGENT_HERDER_AUTOPILOT_JUDGE_MODEL", "MiniMax-M3"),
        harnesses: Vec::new(),
        sessions: Vec::new(),
        wait_for_quota_harnesses: Vec::new(),
        wait_for_quota_sessions: Vec::new(),
        other: Map::new(),
    }
}
/// Overlays a persisted document on the defaults, so that a file missing newer
/// fields still reads. The version is always written as 8.
pub fn parse_file(env: Env, persisted: &Value) -> Result<File, Failure> {
    let overlay = persisted.as_object().ok_or(Failure::Unavailable)?;
    let mut merged = serde_json::to_value(defaults(env)).map_err(|_| Failure::Unavailable)?;
    if let Some(base) = merged.as_object_mut() {
        base.extend(overlay.clone());
        base.insert("version".into(), json!(8));
    }
    serde_json::from_value(merged).map_err(|_| Failure::Unavailable)
}
/// A request body as JSON. An empty body reads as `{}`, as a body without fields does.
pub fn parse_json(bytes: &[u8]) -> Result<Value, Failure> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Ok(json!({}));
    }
    serde_json::from_slice(bytes).map_err(|_| invalid("request body must be JSON"))
}
pub fn parse_global(body: &Value) -> Result<GlobalPut, Failure> {
    let fields = fields(body);
    if RUNTIME_KEYS.iter().any(|key| fields.contains_key(*key)) {
        parse_runtime(&fields).map(|runtime| GlobalPut::Runtime(Box::new(runtime)))
    } else {
        parse_options(&fields).map(GlobalPut::Options)
    }
}
fn parse_options(fields: &Map<String, Value>) -> Result<GlobalOptions, Failure> {
    let (enabled, wait, fallback) = (
        fields.get("enabled"),
        fields.get("waitForQuota"),
        fields.get("fallbackForQuota"),
    );
    if [enabled, wait, fallback]
        .iter()
        .flatten()
        .any(|value| !value.is_boolean())
    {
        return Err(invalid("enabled and waitForQuota must be booleans"));
    }
    let recover_within_minutes = recover_within(fields)?;
    if enabled.is_none()
        && wait.is_none()
        && fallback.is_none()
        && recover_within_minutes.is_none()
    {
        return Err(invalid("enabled or waitForQuota is required"));
    }
    Ok(GlobalOptions {
        enabled: boolean(enabled),
        wait_for_quota: boolean(wait),
        fallback_for_quota: boolean(fallback),
        recover_within_minutes,
    })
}
/// How long after its last work a session may still be recovered. Absent keeps the saved value.
fn recover_within(fields: &Map<String, Value>) -> Result<Option<u64>, Failure> {
    const KEY: &str = "recoverWithinMinutes";
    fields
        .get(KEY)
        .map(|value| bounded_integer(Some(value), 1, MAX_RECOVER_WITHIN_MINUTES, KEY))
        .transpose()
}
fn parse_runtime(fields: &Map<String, Value>) -> Result<Runtime, Failure> {
    Ok(Runtime {
        enabled: required_bool(fields, "enabled")?,
        wait_for_quota: optional_bool(fields, "waitForQuota", "waitForQuota must be a boolean")?,
        fallback_for_quota: optional_bool(
            fields,
            "fallbackForQuota",
            "fallbackForQuota must be a boolean",
        )?,
        pin_active_sessions: required_bool(fields, "pinActiveSessions")?,
        rollover_expired_cache: required_bool(fields, "rolloverExpiredCache")?,
        move_pinned_on_rollover: required_bool(fields, "movePinnedOnRollover")?,
        inventory_window_hours: bounded_integer(
            fields.get("inventoryWindowHours"),
            1,
            MAX_INVENTORY_HOURS,
            "inventoryWindowHours",
        )?,
        evidence_message_count: bounded_integer(
            fields.get("evidenceMessageCount"),
            2,
            MAX_EVIDENCE_MESSAGES,
            "evidenceMessageCount",
        )?,
        recover_on_failure: optional_bool(
            fields,
            "recoverOnFailure",
            "autocontinue recovery settings must be boolean",
        )?,
        recover_on_disconnect: optional_bool(
            fields,
            "recoverOnDisconnect",
            "autocontinue recovery settings must be boolean",
        )?,
        recover_within_minutes: recover_within(fields)?,
        watchdog_enabled: required_bool(fields, "watchdogEnabled")?,
        watchdog_interval_seconds: bounded_integer(
            fields.get("watchdogIntervalSeconds"),
            5,
            300,
            "watchdogIntervalSeconds",
        )?,
        stalled_turn_minutes: bounded_integer(
            fields.get("stalledTurnMinutes"),
            1,
            120,
            "stalledTurnMinutes",
        )?,
        judge_model: model_text(fields, "judgeModel")?,
        autopilot_judge_model: model_text(fields, "autopilotJudgeModel")?,
    })
}
/// The harness or session edit of a `PUT`. Session bodies also need a `cwd`.
pub fn parse_change(body: &Value, session: bool) -> Result<Change, Failure> {
    let fields = fields(body);
    let (enabled, wait, fallback) = (
        fields.get("enabled"),
        fields.get("waitForQuota"),
        fields.get("fallbackForQuota"),
    );
    if fallback.is_some_and(|value| !(value.is_null() || value.is_boolean())) {
        return Err(invalid("fallbackForQuota must be a boolean or null"));
    }
    if fallback.is_some() && wait.is_none() {
        return Err(invalid("waitForQuota is required with fallbackForQuota"));
    }
    let cwd_missing = session && cwd_text(&fields).is_none();
    if (enabled.is_none() && wait.is_none()) || cwd_missing {
        let message = if session {
            SESSION_REQUIRED
        } else {
            HARNESS_REQUIRED
        };
        return Err(invalid(message));
    }
    if enabled.is_some_and(|value| !value.is_boolean()) {
        return Err(invalid("enabled must be a boolean"));
    }
    if wait.is_some_and(|value| !(value.is_null() || value.is_boolean())) {
        return Err(invalid("waitForQuota must be a boolean or null"));
    }
    Ok(Change {
        enabled: boolean(enabled),
        wait: wait.map(Value::as_bool),
        fallback: boolean(fallback),
    })
}
/// The session `PUT` body as its raw cwd and its edit.
pub fn parse_session_put(body: &Value) -> Result<(String, Change), Failure> {
    let change = parse_change(body, true)?;
    let cwd = cwd_text(&fields(body)).unwrap_or_default();
    Ok((cwd, change))
}
/// The `cwd` query of a session read, which defaults to `/` when empty or absent.
pub fn query_cwd(raw: Option<&str>) -> String {
    raw.filter(|cwd| !cwd.is_empty()).unwrap_or("/").to_owned()
}
pub fn known_harness(raw: &str) -> Result<&'static str, Failure> {
    HARNESSES
        .iter()
        .find(|harness| **harness == raw)
        .copied()
        .ok_or_else(|| invalid(UNSUPPORTED_HARNESS))
}
pub fn target(harness: &str, session_id: &str, cwd: &str) -> Result<Target, Failure> {
    Ok(Target {
        harness: known_harness(harness)?,
        session_id: bounded(session_id, "sessionId")?,
        cwd: normalize_cwd(cwd)?,
    })
}
/// Lexical path normalization in the manner of Node's `path.normalize`: repeated
/// separators and `.` go, `..` climbs, and a trailing slash stays.
pub fn normalize_cwd(raw: &str) -> Result<String, Failure> {
    let text = bounded(raw, "cwd")?;
    let absolute = text.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for segment in text.split('/') {
        match segment {
            "" | "." => {}
            ".." => match parts.last() {
                Some(last) if *last != ".." => {
                    parts.pop();
                }
                _ if !absolute => parts.push(".."),
                _ => {}
            },
            name => parts.push(name),
        }
    }
    let body = parts.join("/");
    let mut normalized = match (absolute, body.is_empty()) {
        (true, _) => format!("/{body}"),
        (false, true) => ".".to_owned(),
        (false, false) => body,
    };
    if text.ends_with('/') && !normalized.ends_with('/') {
        normalized.push('/');
    }
    Ok(normalized)
}
/// The status and body of a failed request.
pub fn failure_body(failure: &Failure) -> (StatusCode, Value) {
    match failure {
        Failure::Invalid(message) => (StatusCode::BAD_REQUEST, json!({"error": message})),
        Failure::Unavailable => (
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "Session autostart settings are unavailable"}),
        ),
    }
}
/// Stored cwds are normalized, but a legacy row may carry an alias of the same path.
fn same_cwd(stored: &str, cwd: &str) -> bool {
    normalize_cwd(stored).is_ok_and(|normalized| normalized == cwd)
}
fn invalid(message: impl Into<String>) -> Failure {
    Failure::Invalid(message.into())
}
fn fields(body: &Value) -> Map<String, Value> {
    body.as_object().cloned().unwrap_or_default()
}
fn boolean(value: Option<&Value>) -> Option<bool> {
    value.and_then(Value::as_bool)
}
fn cwd_text(fields: &Map<String, Value>) -> Option<String> {
    fields
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|cwd| !cwd.is_empty())
        .map(str::to_owned)
}
fn bounded(value: &str, label: &str) -> Result<String, Failure> {
    let trimmed = value.trim();
    if trimmed.is_empty() || value.len() > MAX_TEXT {
        return Err(invalid(format!("{label} must be bounded non-empty text")));
    }
    Ok(trimmed.to_owned())
}
fn required_bool(fields: &Map<String, Value>, key: &str) -> Result<bool, Failure> {
    fields
        .get(key)
        .and_then(Value::as_bool)
        .ok_or_else(|| invalid(RUNTIME_REQUIRED))
}
fn optional_bool(
    fields: &Map<String, Value>,
    key: &str,
    message: &str,
) -> Result<Option<bool>, Failure> {
    match fields.get(key) {
        None => Ok(None),
        Some(value) => value.as_bool().map(Some).ok_or_else(|| invalid(message)),
    }
}
fn bounded_integer(value: Option<&Value>, min: u64, max: u64, field: &str) -> Result<u64, Failure> {
    let number = value
        .and_then(Value::as_f64)
        .ok_or_else(|| invalid(RUNTIME_REQUIRED))?;
    let in_range = number.fract() == 0.0 && number >= min as f64 && number <= max as f64;
    if in_range {
        Ok(number as u64)
    } else {
        Err(invalid(format!(
            "{field} must be an integer from {min} to {max}"
        )))
    }
}
fn model_text(fields: &Map<String, Value>, key: &str) -> Result<String, Failure> {
    let raw = fields
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(RUNTIME_REQUIRED))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || raw.len() > MAX_MODEL {
        return Err(invalid(format!("{key} must be bounded text")));
    }
    Ok(trimmed.to_owned())
}
