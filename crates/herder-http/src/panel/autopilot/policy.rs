//! The persisted autopilot policy (`autopilot-policy.json`): strict validation,
//! the effective policy the UI reads (persisted file, legacy environment or
//! default), and whether it allows a session. Every function here is pure; the
//! file and environment are read at the edge and passed in.
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, path::Path};

pub(super) const HARNESSES: [&str; 7] = ["codex", "opencode", "claude", "hermes", "zcode", "chatgpt", "zai"];
const INGRESS_ID: &str = "codex-stop-hook-v1";
const DEFAULT_MAX_CONTINUATIONS: u64 = 3;
const MAX_CONTINUATIONS: u64 = 100;
const DEFAULT_DELAY_MS: u64 = 30 * 60 * 1_000;
const MAX_DELAY_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const MAX_TEXT: usize = 512;
static NULL: Value = Value::Null;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Persisted {
    pub revision: String,
    pub policy: Value,
}

/// What the policy file holds right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Loaded {
    Absent,
    Valid(Persisted),
    Invalid(String),
}

/// The pre-file arming from the environment; it applies only while no file exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Legacy {
    pub all_ingress: bool,
    pub session_ids: Vec<String>,
}

/// The policy the UI shows, with where it came from.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Effective {
    pub policy: Value,
    pub source: &'static str,
    pub revision: String,
    pub coverage: &'static str,
    pub error: Option<String>,
    pub legacy: Option<Legacy>,
}

/// The decision for a `PUT /api/autopilot/policy` body.
#[derive(Debug, PartialEq)]
pub(super) enum Put {
    Write(Value),
    Invalid(String),
    Conflict,
}

pub(super) fn default_policy() -> Value {
    json!({
        "schemaVersion": 1,
        "enabled": false,
        "harnesses": HARNESSES,
        "scope": {"mode": "all_ingress"},
        "maxContinuationsPerSession": DEFAULT_MAX_CONTINUATIONS,
        "timeout": {"mode": "auto_continue", "delayMs": DEFAULT_DELAY_MS},
        "card": {"includeUserMessage": true, "includeAssistantMessage": true, "includeReason": true},
        "judgeMode": "llm",
    })
}

/// Strictly validate policy JSON and canonicalize it (stable allowlist order, deduplicated harnesses).
pub(super) fn normalize(value: &Value) -> Result<Value, String> {
    let object = object_of(value, "policy")?;
    exact_keys(
        object,
        &["schemaVersion", "enabled", "harnesses", "scope", "maxContinuationsPerSession", "timeout", "card", "judgeMode"],
        "policy",
    )?;
    if field(object, "schemaVersion").as_u64() != Some(1) {
        return Err("unknown policy schemaVersion".into());
    }
    let enabled = field(object, "enabled").as_bool().ok_or("policy.enabled must be boolean")?;
    let max = field(object, "maxContinuationsPerSession")
        .as_u64()
        .filter(|n| *n <= MAX_CONTINUATIONS)
        .ok_or("policy.maxContinuationsPerSession must be an integer from 0 to 100")?;
    let judge = if field(object, "judgeMode").as_str() == Some("self") { "self" } else { "llm" };
    Ok(json!({
        "schemaVersion": 1,
        "enabled": enabled,
        "harnesses": harnesses(object.get("harnesses"))?,
        "scope": scope(field(object, "scope"))?,
        "maxContinuationsPerSession": max,
        "timeout": timeout(field(object, "timeout"))?,
        "card": card(field(object, "card"))?,
        "judgeMode": judge,
    }))
}

/// Parse the whole policy file: the envelope, its revision and timestamp, and the policy inside.
pub(super) fn parse_document(document: &Value) -> Result<Persisted, String> {
    let object = object_of(document, "policy file")?;
    exact_keys(object, &["schemaVersion", "revision", "updatedAt", "policy"], "policy file")?;
    if field(object, "schemaVersion").as_u64() != Some(1) {
        return Err("unknown policy file schemaVersion".into());
    }
    let revision = field(object, "revision")
        .as_str()
        .filter(|r| !r.is_empty() && r.len() <= MAX_TEXT)
        .ok_or("policy file revision is invalid")?;
    field(object, "updatedAt")
        .as_str()
        .filter(|u| chrono::DateTime::parse_from_rfc3339(u).is_ok())
        .ok_or("policy file updatedAt is invalid")?;
    Ok(Persisted {
        revision: revision.to_owned(),
        policy: normalize(field(object, "policy"))?,
    })
}

/// The document written for a saved policy.
pub(super) fn document(policy: &Value, revision: &str, updated_at: &str) -> Value {
    json!({"schemaVersion": 1, "revision": revision, "policy": policy, "updatedAt": updated_at})
}

/// The environment arming: `AGENT_HERDER_AUTOPILOT_ALL_SESSIONS=1` or a comma list of session IDs.
pub(super) fn legacy_from_env(all: Option<&str>, session_ids: Option<&str>) -> Option<Legacy> {
    let all_ingress = all == Some("1");
    let ids: BTreeMap<String, ()> = session_ids
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(|id| (id.to_owned(), ()))
        .collect();
    (all_ingress || !ids.is_empty()).then(|| Legacy {
        all_ingress,
        session_ids: ids.into_keys().collect(),
    })
}

/// Persisted policy first, then the legacy environment, then the default.
/// A corrupt file fails closed: the policy is off and the error is shown.
pub(super) fn resolve(loaded: Loaded, legacy: Option<Legacy>) -> Effective {
    match (loaded, legacy) {
        (Loaded::Invalid(error), _) => Effective {
            policy: default_policy(),
            source: "error",
            revision: "invalid".into(),
            coverage: "none",
            error: Some(error),
            legacy: None,
        },
        (Loaded::Valid(saved), _) => Effective {
            coverage: coverage_for(&saved.policy),
            policy: saved.policy,
            source: "persisted",
            revision: saved.revision,
            error: None,
            legacy: None,
        },
        (Loaded::Absent, Some(legacy)) => Effective {
            policy: legacy_policy(&legacy),
            source: "legacy",
            revision: "legacy".into(),
            coverage: if legacy.all_ingress { "codex-ingress" } else { "codex-selected-sessions" },
            error: None,
            legacy: Some(legacy),
        },
        (Loaded::Absent, None) => Effective {
            policy: default_policy(),
            source: "default",
            revision: "default".into(),
            coverage: "none",
            error: None,
            legacy: None,
        },
    }
}

/// The body of `PUT /api/autopilot/policy` against what the file holds now.
/// Compare-and-swap: the expected revision must match the stored one, and an unreadable file never matches.
pub(super) fn decide_put(body: &Value, loaded: &Loaded, updated_at: &str, revision: &str) -> Put {
    let required = "policy and expectedRevision are required";
    let Some(object) = body.as_object() else {
        return Put::Invalid(required.into());
    };
    let expected = match object.get("expectedRevision") {
        Some(Value::Null) => None,
        Some(Value::String(saved)) => Some(saved.as_str()),
        _ => return Put::Invalid(required.into()),
    };
    let Some(raw) = object.get("policy") else {
        return Put::Invalid(required.into());
    };
    let policy = match normalize(raw) {
        Ok(policy) => policy,
        Err(message) => return Put::Invalid(message),
    };
    let current = match loaded {
        Loaded::Absent => None,
        Loaded::Valid(saved) => Some(saved.revision.as_str()),
        Loaded::Invalid(_) => return Put::Conflict,
    };
    if current != expected {
        return Put::Conflict;
    }
    Put::Write(document(&policy, revision, updated_at))
}

/// The `GET /api/autopilot/policy` body (also the reply to a saved policy).
pub(super) fn state_view(effective: &Effective) -> Value {
    let mut view = json!({
        "policy": effective.policy,
        "source": effective.source,
        "revision": effective.revision,
        "coverage": effective.coverage,
    });
    if let Some(error) = &effective.error {
        view["error"] = json!(error);
    }
    view
}

pub(super) fn is_harness(name: &str) -> bool {
    HARNESSES.contains(&name)
}

pub(super) fn enabled(policy: &Value) -> bool {
    policy["enabled"].as_bool() == Some(true)
}

pub(super) fn harness_names(policy: &Value) -> Vec<&str> {
    policy["harnesses"].as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

/// Whether the effective policy switches this session on. Codex selectors are matched exactly;
/// other harnesses follow their harness switch. Legacy arming only ever covers Codex.
pub(super) fn allows(effective: &Effective, harness: &str, session_id: &str, cwd: &str) -> bool {
    if harness == "codex" {
        return match (&effective.legacy, effective.source) {
            (_, "legacy") => effective
                .legacy
                .as_ref()
                .is_some_and(|legacy| legacy.all_ingress || legacy.session_ids.iter().any(|id| id == session_id)),
            _ => selector_allowed(&effective.policy, session_id, cwd),
        };
    }
    effective.source != "legacy" && enabled(&effective.policy) && harness_names(&effective.policy).contains(&harness)
}

fn selector_allowed(policy: &Value, session_id: &str, cwd: &str) -> bool {
    if !enabled(policy) || !harness_names(policy).contains(&"codex") {
        return false;
    }
    if policy["scope"]["mode"].as_str() == Some("all_ingress") {
        return true;
    }
    let wanted = canonical_cwd(cwd);
    policy["scope"]["selectors"].as_array().into_iter().flatten().any(|selector| {
        selector["sessionId"].as_str() == Some(session_id)
            && selector["cwd"].as_str().map(canonical_cwd).as_deref() == Some(wanted.as_str())
    })
}

pub(super) fn coverage_for(policy: &Value) -> &'static str {
    let harnesses = harness_names(policy);
    if !enabled(policy) || harnesses.is_empty() {
        "none"
    } else if harnesses.iter().any(|h| *h != "codex") {
        "enabled-harnesses"
    } else if policy["scope"]["mode"].as_str() == Some("all_ingress") {
        "codex-ingress"
    } else {
        "codex-selected-sessions"
    }
}

fn legacy_policy(legacy: &Legacy) -> Value {
    let mut policy = default_policy();
    policy["enabled"] = json!(true);
    policy["harnesses"] = json!(["codex"]);
    policy["scope"] = if legacy.all_ingress {
        json!({"mode": "all_ingress"})
    } else {
        let selectors: Vec<Value> = legacy
            .session_ids
            .iter()
            .map(|id| json!({"harness": "codex", "sessionId": id, "conversationId": id, "cwd": "/", "ingressId": INGRESS_ID}))
            .collect();
        json!({"mode": "allowlist", "selectors": selectors})
    };
    policy
}

fn harnesses(value: Option<&Value>) -> Result<Vec<&'static str>, String> {
    let Some(value) = value else {
        // Policies written before the multi-harness UI were Codex-only.
        return Ok(vec!["codex"]);
    };
    let rows = value.as_array().ok_or("policy.harnesses must be an array")?;
    let mut chosen = Vec::new();
    for row in rows {
        let name = row
            .as_str()
            .and_then(|s| HARNESSES.iter().copied().find(|h| *h == s))
            .ok_or("policy.harnesses contains an unsupported harness")?;
        chosen.push(name);
    }
    Ok(HARNESSES.into_iter().filter(|h| chosen.contains(h)).collect())
}

fn scope(value: &Value) -> Result<Value, String> {
    let object = object_of(value, "policy.scope")?;
    if field(object, "mode").as_str() == Some("all_ingress") {
        exact_keys(object, &["mode"], "policy.scope")?;
        return Ok(json!({"mode": "all_ingress"}));
    }
    exact_keys(object, &["mode", "selectors"], "policy.scope")?;
    if field(object, "mode").as_str() != Some("allowlist") {
        return Err("policy.scope must be all_ingress or allowlist".into());
    }
    let rows = field(object, "selectors")
        .as_array()
        .ok_or("policy.scope must be all_ingress or allowlist")?;
    let mut unique = BTreeMap::new();
    for row in rows {
        let selector = selector(row)?;
        unique.insert(selector_key(&selector), selector);
    }
    Ok(json!({"mode": "allowlist", "selectors": unique.into_values().collect::<Vec<_>>()}))
}

fn selector(value: &Value) -> Result<Value, String> {
    let object = object_of(value, "selector")?;
    exact_keys(object, &["harness", "sessionId", "conversationId", "cwd", "ingressId"], "selector")?;
    if field(object, "harness").as_str() != Some("codex") || field(object, "ingressId").as_str() != Some(INGRESS_ID) {
        return Err("Codex selectors must use the installed Codex Stop ingress".into());
    }
    let session_id = text(field(object, "sessionId"), "selector.sessionId")?;
    let conversation = text(field(object, "conversationId"), "selector.conversationId")?;
    if conversation != session_id {
        return Err("selector.conversationId must equal selector.sessionId for schema v1".into());
    }
    let cwd = text(field(object, "cwd"), "selector.cwd")?;
    if !Path::new(&cwd).is_absolute() {
        return Err("selector.cwd must be an absolute path".into());
    }
    Ok(json!({
        "harness": "codex",
        "sessionId": session_id,
        "conversationId": conversation,
        "cwd": canonical_cwd(&cwd),
        "ingressId": INGRESS_ID,
    }))
}

fn selector_key(selector: &Value) -> String {
    json!([selector["harness"], selector["sessionId"], selector["conversationId"], selector["cwd"], selector["ingressId"]]).to_string()
}

fn timeout(value: &Value) -> Result<Value, String> {
    let object = object_of(value, "policy.timeout")?;
    exact_keys(object, &["mode", "delayMs"], "policy.timeout")?;
    let mode = field(object, "mode")
        .as_str()
        .filter(|m| *m == "hold" || *m == "auto_continue")
        .ok_or("policy.timeout.mode is invalid")?;
    let delay = field(object, "delayMs")
        .as_u64()
        .filter(|ms| *ms <= MAX_DELAY_MS)
        .ok_or("policy.timeout.delayMs is invalid")?;
    Ok(json!({"mode": mode, "delayMs": delay}))
}

fn card(value: &Value) -> Result<Value, String> {
    let object = object_of(value, "policy.card")?;
    exact_keys(object, &["includeUserMessage", "includeAssistantMessage", "includeReason"], "policy.card")?;
    let flag = |key: &str| field(object, key).as_bool().ok_or("policy.card fields must be boolean");
    Ok(json!({
        "includeUserMessage": flag("includeUserMessage")?,
        "includeAssistantMessage": flag("includeAssistantMessage")?,
        "includeReason": flag("includeReason")?,
    }))
}

fn object_of<'a>(value: &'a Value, label: &str) -> Result<&'a Map<String, Value>, String> {
    value.as_object().ok_or_else(|| format!("{label} must be an object"))
}

fn field<'a>(object: &'a Map<String, Value>, key: &str) -> &'a Value {
    object.get(key).unwrap_or(&NULL)
}

/// Reject unknown fields so a future schema cannot become active by accident.
fn exact_keys(object: &Map<String, Value>, allowed: &[&str], label: &str) -> Result<(), String> {
    match object.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => Err(format!("unknown {label} field '{key}'")),
        None => Ok(()),
    }
}

fn text(value: &Value, label: &str) -> Result<String, String> {
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= MAX_TEXT)
        .map(|s| s.trim().to_owned())
        .ok_or_else(|| format!("{label} must be non-empty text"))
}

/// A project path without a trailing separator (the root stays `/`).
fn canonical_cwd(cwd: &str) -> String {
    match cwd.strip_suffix('/') {
        Some(trimmed) if !trimmed.is_empty() => trimmed.to_owned(),
        _ => cwd.to_owned(),
    }
}

#[cfg(test)]
mod tests;
