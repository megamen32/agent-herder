//! Pure decisions for the ZCode cold Queue continuation. Port of the eligibility,
//! fingerprint, probe and annotation logic in `src/adapters/zcode-cold-continuation.ts`.
//! No I/O and no clock: the edge reads rows, probes the runtime, and passes results in.
use super::directory::bare;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

pub const CONTRACT: &str = "cold-queue-subscription-v1";
const UNSUPPORTED: &str = "unsupported-no-idle-admission-v1";
pub const MAX_ROWS: usize = 10_000;
const MAX_MODEL_BYTES: usize = 65_536;
const MAX_HISTORY_BYTES: usize = 16 * 1024 * 1024;
const MAX_STATE_BYTES: usize = 20 * 1024 * 1024;
const RUNTIME_NOT_READY: &str = "Session runtime is not ready";

#[cfg(test)]
mod tests;

pub type Row = Map<String, Value>;

/// Closed failure codes; each names the first condition that cannot be proven safe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Failure {
    SourceUnavailable,
    SourceUnbounded,
    SessionUnverified,
    WorkspaceUnverified,
    PendingNativeInput,
    PromotedInputUnsettled,
    UnfinishedNativeTurn,
    NativeHumanStop,
    NativeRuntimeOwner,
    NativeGoal,
    UnfinishedNativeWork,
    ModelUnverified,
    PermissionUnverified,
    PersistedStateChanged,
    RuntimeNotIdle,
    QueueNotEmpty,
    ModelChanged,
    PermissionChanged,
    NativePreparationUnknown,
}

impl Failure {
    pub fn code(self) -> &'static str {
        use Failure::*;
        match self {
            SourceUnavailable => "source_unavailable",
            SourceUnbounded => "source_unbounded",
            SessionUnverified => "session_unverified",
            WorkspaceUnverified => "workspace_unverified",
            PendingNativeInput => "pending_native_input",
            PromotedInputUnsettled => "promoted_input_unsettled",
            UnfinishedNativeTurn => "unfinished_native_turn",
            NativeHumanStop => "native_human_stop",
            NativeRuntimeOwner => "native_runtime_owner",
            NativeGoal => "native_goal",
            UnfinishedNativeWork => "unfinished_native_work",
            ModelUnverified => "model_unverified",
            PermissionUnverified => "permission_unverified",
            PersistedStateChanged => "persisted_state_changed",
            RuntimeNotIdle => "runtime_not_idle",
            QueueNotEmpty => "queue_not_empty",
            ModelChanged => "model_changed",
            PermissionChanged => "permission_changed",
            NativePreparationUnknown => "native_preparation_unknown",
        }
    }
}

/// Raw rows of one exact read transaction. Every table is fetched with at most
/// `MAX_ROWS + 1` rows so an oversized source is detected without loading it whole.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Persisted {
    pub session: Option<Row>,
    pub inputs: Vec<Row>,
    pub turns: Vec<Row>,
    pub presence: Vec<Row>,
    pub targets: Vec<Row>,
    pub model_requests: Vec<Row>,
    pub tools: Vec<Row>,
    pub model_rows: Vec<Row>,
    pub messages: Vec<Row>,
    pub parts: Vec<Row>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Preflight {
    pub session_id: String,
    pub workspace_path: String,
    pub fingerprint: String,
    pub model_selection: Row,
    pub permission: Row,
    pub last_turn_id: Option<String>,
    pub message_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    Loaded,
    RuntimeNotReady,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Loaded,
    Unavailable,
    HumanStop,
    CompareFresh,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Continuation {
    Unavailable,
    HumanStop,
    ColdPreparable { fingerprint: String },
}

fn ensure(ok: bool, code: Failure) -> Result<(), Failure> {
    if ok { Ok(()) } else { Err(code) }
}

fn object(v: &Value) -> Option<&Row> {
    v.as_object()
}

/// JS-compatible canonical JSON: object keys sorted, arrays and scalars as JSON.
pub fn canonical(v: &Value) -> String {
    match v {
        Value::Array(items) => format!(
            "[{}]",
            items.iter().map(canonical).collect::<Vec<_>>().join(",")
        ),
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let body = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), canonical(&map[k])))
                .collect::<Vec<_>>()
                .join(",");
            format!("{{{body}}}")
        }
        other => other.to_string(),
    }
}

fn digest_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn fingerprint(v: &Value) -> String {
    digest_hex(&canonical(v))
}

/// Opaque text identity: non-empty, at most 4096 UTF-16 units, no control characters.
fn text_id(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| {
        !s.is_empty() && s.encode_utf16().count() <= 4096 && !s.chars().any(|c| c.is_control())
    })
}

/// Equivalent of `path.isAbsolute(p) && path.resolve(p) === p` for POSIX paths.
fn normalized_absolute(path: &str) -> bool {
    path == "/"
        || (path.starts_with('/')
            && !path.ends_with('/')
            && path
                .split('/')
                .skip(1)
                .all(|seg| !seg.is_empty() && seg != "." && seg != ".."))
}

fn finite(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}

fn is_zero_or_one(v: &Value) -> bool {
    v == &json!(0) || v == &json!(1)
}

/// Every turn must have a bounded identity and a finished, ordered, valid envelope.
fn settled_turn(t: &Row) -> bool {
    let started = finite(&t.get("started_at").cloned().unwrap_or(Value::Null));
    let completed = finite(&t.get("completed_at").cloned().unwrap_or(Value::Null));
    let status = t.get("status").and_then(Value::as_str).unwrap_or_default();
    t.get("turn_id").and_then(text_id).is_some()
        && ["completed", "error", "cancelled"].contains(&status)
        && matches!((started, completed), (Some(s), Some(c)) if c >= s)
        && t.get("cancelled_by_user").is_some_and(is_zero_or_one)
}

fn finished_work(r: &Row) -> bool {
    let started = finite(&r.get("started_at").cloned().unwrap_or(Value::Null));
    let completed = finite(&r.get("completed_at").cloned().unwrap_or(Value::Null));
    let status = r.get("status").map(|s| s.to_string()).unwrap_or_default();
    matches!((started, completed), (Some(s), Some(c)) if c >= s)
        && ![
            "\"pending\"",
            "\"running\"",
            "\"in_progress\"",
            "\"started\"",
        ]
        .contains(&status.as_str())
}

fn bounded(rows: &[Row], failure: Failure) -> Result<(), Failure> {
    ensure(rows.len() <= MAX_ROWS, failure)
}

fn data_bytes(rows: &[Row]) -> usize {
    rows.iter()
        .map(|r| r.get("data").and_then(Value::as_str).map_or(0, str::len))
        .sum()
}

/// Row count and total `data` bytes of one source, from `COUNT`/`SUM` in the read transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    pub rows: i64,
    pub bytes: i64,
}

/// Size facts of the sources whose content the proof loads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sizes {
    pub model: Size,
    pub messages: Size,
    pub parts: Size,
}

/// Pure size gate, decided before any row content is fetched. Same limits and codes as
/// `readZcodeColdPreflight`: model selection up to 64 KiB, each history table up to
/// `MAX_ROWS` rows, history up to 16 MiB combined. The first unprovable condition wins.
pub fn size_gate(sizes: Sizes) -> Result<(), Failure> {
    use Failure::*;
    ensure(sizes.model.bytes <= MAX_MODEL_BYTES as i64, ModelUnverified)?;
    ensure(
        sizes.messages.rows <= MAX_ROWS as i64 && sizes.parts.rows <= MAX_ROWS as i64,
        SourceUnbounded,
    )?;
    ensure(
        sizes.messages.bytes.saturating_add(sizes.parts.bytes) <= MAX_HISTORY_BYTES as i64,
        SourceUnbounded,
    )
}

/// Pure eligibility proof. The first unprovable condition wins, in the TS order.
pub fn preflight(session_id: &str, p: &Persisted) -> Result<Preflight, Failure> {
    use Failure::*;
    ensure(text_id(&json!(session_id)).is_some(), SessionUnverified)?;
    let session = p.session.as_ref().ok_or(SessionUnverified)?;
    ensure(
        session.get("id") == Some(&json!(session_id))
            && session.get("revert").is_some_and(Value::is_null)
            && session.get("time_deleted").is_some_and(Value::is_null),
        SessionUnverified,
    )?;
    let directory = session
        .get("directory")
        .and_then(text_id)
        .map(bare)
        .filter(|d| normalized_absolute(d));
    let directory = directory.ok_or(WorkspaceUnverified)?;
    let workspace = session
        .get("workspace_id")
        .is_some_and(|w| w.is_null() || w == &json!(directory));
    ensure(workspace, WorkspaceUnverified)?;
    for rows in [
        &p.inputs,
        &p.turns,
        &p.presence,
        &p.targets,
        &p.model_requests,
        &p.tools,
    ] {
        bounded(rows, SourceUnbounded)?;
    }
    ensure(
        p.model_rows.len() == 1
            && p.model_rows[0]
                .get("data")
                .is_some_and(|d| d.as_str().is_some_and(|s| s.len() <= MAX_MODEL_BYTES)),
        ModelUnverified,
    )?;
    bounded(&p.messages, SourceUnbounded)?;
    bounded(&p.parts, SourceUnbounded)?;
    ensure(
        data_bytes(&p.messages) + data_bytes(&p.parts) <= MAX_HISTORY_BYTES,
        SourceUnbounded,
    )?;
    ensure(p.presence.is_empty(), NativeRuntimeOwner)?;
    ensure(p.targets.is_empty(), NativeGoal)?;
    let settled_input = |s: &str| ["promoted", "cancelled", "discarded", "failed"].contains(&s);
    ensure(
        p.inputs.iter().all(|i| {
            i.get("status")
                .and_then(Value::as_str)
                .is_some_and(settled_input)
        }),
        PendingNativeInput,
    )?;
    ensure(p.turns.iter().all(settled_turn), UnfinishedNativeTurn)?;
    let latest = p.turns.last();
    ensure(
        latest.is_none_or(|t| {
            t.get("cancelled_by_user") == Some(&json!(0))
                && t.get("status").and_then(Value::as_str) != Some("cancelled")
        }),
        NativeHumanStop,
    )?;
    ensure(
        p.inputs.iter().all(|i| {
            i.get("status").and_then(Value::as_str) != Some("promoted")
                || i.get("promoted_message_id")
                    .and_then(text_id)
                    .is_some_and(|m| {
                        p.turns
                            .iter()
                            .any(|t| t.get("user_message_id") == Some(&json!(m)))
                    })
        }),
        PromotedInputUnsettled,
    )?;
    ensure(
        p.model_requests.iter().chain(&p.tools).all(finished_work),
        UnfinishedNativeWork,
    )?;
    let model_text = p.model_rows[0]
        .get("data")
        .and_then(Value::as_str)
        .ok_or(ModelUnverified)?;
    let parsed: Value = serde_json::from_str(model_text).map_err(|_| ModelUnverified)?;
    let model_selection = parsed.get("modelSelection").cloned().unwrap_or(Value::Null);
    let permission_text = session
        .get("permission")
        .and_then(Value::as_str)
        .ok_or(PermissionUnverified)?;
    let permission: Value =
        serde_json::from_str(permission_text).map_err(|_| PermissionUnverified)?;
    let model = object(&model_selection).ok_or(ModelUnverified)?;
    ensure(
        model.get("providerId").and_then(text_id).is_some()
            && model.get("modelId").and_then(text_id).is_some(),
        ModelUnverified,
    )?;
    let perm = object(&permission).ok_or(PermissionUnverified)?;
    let modes = ["build", "plan", "edit", "guarded", "auto", "yolo"];
    ensure(
        perm.get("mode")
            .and_then(Value::as_str)
            .is_some_and(|m| modes.contains(&m)),
        PermissionUnverified,
    )?;
    let state = json!({"session":session,"inputs":p.inputs,"turns":p.turns,"presence":p.presence,
        "targets":p.targets,"modelRequests":p.model_requests,"tools":p.tools,"modelSelection":model_selection,
        "permission":permission,"messages":p.messages,"parts":p.parts});
    let canonical_state = canonical(&state);
    ensure(canonical_state.len() <= MAX_STATE_BYTES, SourceUnbounded)?;
    Ok(Preflight {
        session_id: session_id.into(),
        workspace_path: directory.into(),
        fingerprint: digest_hex(&canonical_state),
        model_selection: object(&model_selection).cloned().unwrap_or_default(),
        permission: perm.clone(),
        last_turn_id: latest
            .and_then(|t| t.get("turn_id"))
            .and_then(Value::as_str)
            .map(str::to_owned),
        message_count: p.messages.len(),
    })
}

/// The state just before and after the probe must be the same persisted state.
pub fn unchanged(before: &Preflight, after: &Preflight) -> Result<(), Failure> {
    ensure(
        before.session_id == after.session_id && before.fingerprint == after.fingerprint,
        Failure::PersistedStateChanged,
    )
}

/// Read `session` from a `readSession` payload: nested when present, else the root.
pub fn probe_from_payload(session_id: &str, payload: &Value) -> Probe {
    let nested = payload
        .get("session")
        .filter(|s| s.as_object().is_some_and(|m| !m.is_empty()));
    let source = nested.unwrap_or(payload);
    if source.get("sessionId") == Some(&json!(session_id)) {
        Probe::Loaded
    } else {
        Probe::Unavailable
    }
}

pub fn probe_from_remote_error(message: &str) -> Probe {
    if message == RUNTIME_NOT_READY {
        Probe::RuntimeNotReady
    } else {
        Probe::Unavailable
    }
}

/// Hold is consulted only for a not-ready runtime; an unknown hold is never assumed clear.
pub fn probe_step(probe: Probe, held: Option<bool>) -> Step {
    match (probe, held) {
        (Probe::Loaded, _) => Step::Loaded,
        (Probe::Unavailable, _) => Step::Unavailable,
        (Probe::RuntimeNotReady, None) => Step::Unavailable,
        (Probe::RuntimeNotReady, Some(true)) => Step::HumanStop,
        (Probe::RuntimeNotReady, Some(false)) => Step::CompareFresh,
    }
}

pub fn verdict(before: &Preflight, fresh: &Result<Preflight, Failure>) -> Continuation {
    match fresh {
        Ok(after) if unchanged(before, after).is_ok() => Continuation::ColdPreparable {
            fingerprint: after.fingerprint.clone(),
        },
        _ => Continuation::Unavailable,
    }
}

/// True when the native runtime is already loaded; the session is returned as-is.
pub fn already_loaded(session: &Value) -> bool {
    session.get("meta").and_then(|m| m.get("nativeLoaded")) == Some(&json!(true))
}

/// Replace `meta` fields in place; a null session stays null.
fn with_meta(session: Value, update: impl FnOnce(&mut Row)) -> Value {
    if session.is_null() {
        return session;
    }
    let mut meta = session
        .get("meta")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    update(&mut meta);
    let mut out = session.as_object().cloned().unwrap_or_default();
    out.insert("meta".into(), Value::Object(meta));
    Value::Object(out)
}

/// Attach the observation to the session. Unobserved outcomes disclaim native state.
pub fn annotate(session: Value, outcome: &Continuation, session_id: &str, now_ms: i64) -> Value {
    with_meta(session, |meta| {
        meta.insert("nativeStateObserved".into(), json!(false));
        match outcome {
            Continuation::Unavailable => {}
            Continuation::HumanStop => {
                meta.insert("humanStop".into(), json!(true));
            }
            Continuation::ColdPreparable { fingerprint } => {
                meta.insert("nativeLoaded".into(), json!(false));
                meta.insert(
                    "nativeColdContinuation".into(),
                    json!({
                        "contract": CONTRACT, "sessionId": session_id, "state": "cold_preparable",
                        "fingerprint": fingerprint, "observedAtMs": now_ms,
                    }),
                );
            }
        }
    })
}

/// Directory to ask the live runtime in. A draft has no stored row until its first input, so a
/// failed proof falls back to the directory the task index names.
pub fn probe_workspace<'a>(
    proof: &'a Result<Preflight, Failure>,
    session: &'a Value,
) -> Option<&'a str> {
    match proof {
        Ok(proof) => Some(proof.workspace_path.as_str()),
        Err(_) => session["cwd"].as_str(),
    }
}

/// Live activity of a loaded session. `None` when the payload does not name one, so the
/// catalog status stands. A finished turn is idle here: the runtime is loaded and takes input,
/// while the catalog word for it (`stopped`) reads as a human stop at the owner.
pub fn live_status(payload: &Value) -> Option<&'static str> {
    let source = payload
        .get("session")
        .filter(|s| s.as_object().is_some_and(|m| !m.is_empty()))
        .unwrap_or(payload);
    let runtime = &payload["runtime"];
    let pending = runtime["pendingRequestIds"]
        .as_array()
        .is_some_and(|ids| !ids.is_empty());
    let turn = ["activeTurnId", "activeTurnKind"]
        .iter()
        .any(|key| runtime[key].as_str().is_some_and(|v| !v.is_empty()));
    match source["status"].as_str() {
        _ if pending => Some("needs_input"),
        Some("waiting") => Some("needs_input"),
        _ if turn => Some("running"),
        Some("running") => Some("running"),
        // A failed turn is over, and the session takes the next message. The failure itself stays
        // readable in `meta.nativeLastTurn`.
        Some("idle" | "completed" | "paused" | "error") => Some("idle"),
        _ => None,
    }
}

/// Live-loaded session from a fresh read: `nativeLoaded:true` as in the TS `getSession`, and
/// the activity the runtime itself reports instead of the one guessed from stored rows.
pub fn mark_loaded(session: Value, live: Option<&str>) -> Value {
    let mut out = with_meta(session, |meta| {
        meta.insert("nativeLoaded".into(), json!(true));
    });
    if let (Some(status), Some(row)) = (live, out.as_object_mut()) {
        row.insert("status".into(), json!(status));
        row.insert("needsPermission".into(), json!(status == "needs_input"));
    }
    out
}

/// The capability value advertised by a process; the cold contract only when wired.
pub fn native_continuation(cold_wired: bool) -> &'static str {
    if cold_wired { CONTRACT } else { UNSUPPORTED }
}
