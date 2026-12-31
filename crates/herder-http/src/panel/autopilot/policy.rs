//! The persisted autopilot policy (`autopilot-policy.json`): strict validation,
//! the effective policy the UI reads (persisted file, legacy environment or
//! default), and whether it allows a session. Every function here is pure; the
//! file and environment are read at the edge and passed in.
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, path::Path};

use herder::adapters::{LEGACY_AUTOPILOT_INGRESS as INGRESS_ID, LEGACY_AUTOPILOT_OWNER as LEGACY_OWNER, LEGACY_AUTOPILOT_SWITCHES as LEGACY_SWITCHES};
const DEFAULT_MAX_CONTINUATIONS: u64 = 3;
const MAX_CONTINUATIONS: u64 = 100;
const DEFAULT_DELAY_MS: u64 = 30 * 60 * 1_000;
const MAX_DELAY_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
const MAX_TEXT: usize = 512;
static NULL: Value = Value::Null;

/// Compatibility settings for v1 files that did not carry an ingress mapping.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ScopeBinding {
    pub harness: String,
    pub ingress: String,
}

impl ScopeBinding {
    pub(super) fn from_settings(harness: Option<&str>, ingress: Option<&str>) -> Self {
        Self {
            harness: harness.filter(|id| is_harness(id)).unwrap_or(LEGACY_OWNER).into(),
            ingress: ingress.filter(|id| is_harness(id)).unwrap_or(INGRESS_ID).into(),
        }
    }
}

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
    pub binding: ScopeBinding,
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
        "harnesses": LEGACY_SWITCHES,
        "scope": {"mode": "all_ingress"},
        "maxContinuationsPerSession": DEFAULT_MAX_CONTINUATIONS,
        "timeout": {"mode": "auto_continue", "delayMs": DEFAULT_DELAY_MS},
        "card": {"includeUserMessage": true, "includeAssistantMessage": true, "includeReason": true},
        "judgeMode": "llm",
    })
}

/// Strictly validate policy JSON and canonicalize it (stable allowlist order, deduplicated harnesses).
pub(super) fn normalize(value: &Value, binding: &ScopeBinding) -> Result<Value, String> {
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
        "harnesses": harnesses(object.get("harnesses"), binding)?,
        "scope": scope(field(object, "scope"), binding)?,
        "maxContinuationsPerSession": max,
        "timeout": timeout(field(object, "timeout"))?,
        "card": card(field(object, "card"))?,
        "judgeMode": judge,
    }))
}

/// Parse the whole policy file: the envelope, its revision and timestamp, and the policy inside.
pub(super) fn parse_document(document: &Value, binding: &ScopeBinding) -> Result<Persisted, String> {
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
        policy: normalize(field(object, "policy"), binding)?,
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
pub(super) fn resolve(loaded: Loaded, legacy: Option<Legacy>, binding: ScopeBinding) -> Effective {
    match (loaded, legacy) {
        (Loaded::Invalid(error), _) => Effective {
            policy: default_policy(),
            source: "error",
            revision: "invalid".into(),
            coverage: "none",
            error: Some(error),
            legacy: None,
            binding,
        },
        (Loaded::Valid(saved), _) => Effective {
            coverage: coverage_for(&saved.policy, &binding),
            policy: saved.policy,
            source: "persisted",
            revision: saved.revision,
            error: None,
            legacy: None,
            binding,
        },
        (Loaded::Absent, Some(legacy)) => Effective {
            policy: legacy_policy(&legacy, &binding),
            source: "legacy",
            revision: "legacy".into(),
            coverage: if legacy.all_ingress { "codex-ingress" } else { "codex-selected-sessions" },
            error: None,
            legacy: Some(legacy),
            binding,
        },
        (Loaded::Absent, None) => Effective {
            policy: default_policy(),
            source: "default",
            revision: "default".into(),
            coverage: "none",
            error: None,
            legacy: None,
            binding,
        },
    }
}

/// The body of `PUT /api/autopilot/policy` against what the file holds now.
/// Compare-and-swap: the expected revision must match the stored one, and an unreadable file never matches.
pub(super) fn decide_put(body: &Value, loaded: &Loaded, updated_at: &str, revision: &str, binding: &ScopeBinding) -> Put {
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
    let policy = match normalize(raw, binding) {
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
    !name.is_empty() && name.len() <= MAX_TEXT && !name.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub(super) fn enabled(policy: &Value) -> bool {
    policy["enabled"].as_bool() == Some(true)
}

pub(super) fn harness_names(policy: &Value) -> Vec<&str> {
    policy["harnesses"].as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

/// A policy entry addresses a runtime adapter ID. The old environment is
/// scoped to its original owner only; explicit stop-hook selectors also bind cwd.
pub(super) fn allows(effective: &Effective, harness: &str, session_id: &str, cwd: &str) -> bool {
    if effective.source == "legacy" {
        return harness == effective.binding.harness && effective.legacy.as_ref().is_some_and(|legacy| {
            legacy.all_ingress || legacy.session_ids.iter().any(|id| id == session_id)
        });
    }
    if !enabled(&effective.policy) || !harness_names(&effective.policy).contains(&harness) {
        return false;
    }
    let scope = &effective.policy["scope"];
    if scope["mode"] == "all_ingress" {
        return true;
    }
    let mut scoped = false;
    let wanted = canonical_cwd(cwd);
    for selector in scope["selectors"].as_array().into_iter().flatten().filter(|s| s["harness"] == harness) {
        scoped = true;
        if selector["sessionId"] == session_id
            && selector["cwd"].as_str().map(canonical_cwd).as_deref() == Some(wanted.as_str())
        {
            return true;
        }
    }
    // Other adapters retain their harness switch unless the owner explicitly scoped it.
    !scoped && harness != effective.binding.harness
}

pub(super) fn coverage_for(policy: &Value, binding: &ScopeBinding) -> &'static str {
    let harnesses = harness_names(policy);
    if !enabled(policy) || harnesses.is_empty() {
        "none"
    } else if harnesses.iter().any(|h| *h != binding.harness) {
        "enabled-harnesses"
    } else if policy["scope"]["mode"].as_str() == Some("all_ingress") {
        "codex-ingress"
    } else {
        "codex-selected-sessions"
    }
}

fn legacy_policy(legacy: &Legacy, binding: &ScopeBinding) -> Value {
    let mut policy = default_policy();
    policy["enabled"] = json!(true);
    policy["harnesses"] = json!([binding.harness]);
    policy["scope"] = if legacy.all_ingress {
        json!({"mode": "all_ingress"})
    } else {
        let selectors: Vec<Value> = legacy
            .session_ids
            .iter()
            .map(|id| json!({"harness": binding.harness, "sessionId": id, "conversationId": id, "cwd": "/", "ingressId": binding.ingress}))
            .collect();
        json!({"mode": "allowlist", "selectors": selectors})
    };
    policy
}

fn harnesses<'a>(value: Option<&'a Value>, binding: &'a ScopeBinding) -> Result<Vec<&'a str>, String> {
    let Some(value) = value else {
        // Policies written before the multi-harness UI were Codex-only.
        return Ok(vec![binding.harness.as_str()]);
    };
    let rows = value.as_array().ok_or("policy.harnesses must be an array")?;
    let mut chosen = Vec::new();
    for row in rows {
        let name = row
            .as_str()
            .filter(|s| is_harness(s))
            .ok_or("policy.harnesses contains an unsupported harness")?;
        chosen.push(name);
    }
    chosen.sort_unstable_by_key(|name| (LEGACY_SWITCHES.iter().position(|id| id == name).unwrap_or(usize::MAX), *name));
    chosen.dedup();
    Ok(chosen)
}

fn scope(value: &Value, binding: &ScopeBinding) -> Result<Value, String> {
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
        let selector = selector(row, binding)?;
        unique.insert(selector_key(&selector), selector);
    }
    Ok(json!({"mode": "allowlist", "selectors": unique.into_values().collect::<Vec<_>>()}))
}

fn selector(value: &Value, binding: &ScopeBinding) -> Result<Value, String> {
    let object = object_of(value, "selector")?;
    exact_keys(object, &["harness", "sessionId", "conversationId", "cwd", "ingressId"], "selector")?;
    let harness = field(object, "harness").as_str().filter(|id| is_harness(id)).ok_or("invalid selector harness")?;
    let ingress = text(field(object, "ingressId"), "selector.ingressId")?;
    if harness == binding.harness && ingress != binding.ingress {
        return Err("selector must use the installed stop ingress".into());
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
        "harness": harness,
        "sessionId": session_id,
        "conversationId": conversation,
        "cwd": canonical_cwd(&cwd),
        "ingressId": ingress,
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
