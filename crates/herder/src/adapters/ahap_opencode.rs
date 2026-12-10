//! Generic client of existing TypeScript AHAP adapters (historical OpenCode name).
//! This module owns no ledger; the scoped authority persists intents/receipts.
#[path = "zcode/recovery.rs"]
mod admission_readback;
mod browser_interrupt;
mod chatgpt_turn;

use crate::{
    adapters::{
        ahap::{AhapClient, AhapError},
        browser::RecoveryInput,
    },
    application::{
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff,
            session_recovery::{RecoveryListing, RecoveryPage},
        },
        target::RegistryUnavailable,
    },
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeReceipt, NativeSessionReader, Observation, ReadError,
            RequestKey, SendMode, SendPayload, SessionActivity, SessionSnapshot, SubmitError,
        },
        address::{
            Authorization, Availability, Capability, CapabilityVersion, InstanceRef,
            SessionAddress, Support,
        },
        recovery::{
            RecoveryBoundary, RecoveryControl, RecoveryCredential, RecoveryPermit, RecoveryRoute,
            SameRouteRetry,
        },
    },
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, path::PathBuf, sync::Arc};

#[derive(Clone)]
pub struct AhapOpenCode {
    client: Arc<AhapClient>,
    instance: InstanceRef,
    cwd: PathBuf,
    name: String,
    policy: AhapPortPolicy,
    automatic_delivery: bool,
}

/// Trusted per-instance configuration for the shared AHAP port.
#[derive(Clone, Debug)]
pub struct AhapPortPolicy {
    pub harness: String,
    pub initial_delivery_mode: SendMode,
}
impl crate::application::scoped_stop::registration::BoundedSessionProbe for AhapOpenCode {
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }
    fn harness(&self) -> &str {
        &self.policy.harness
    }
    fn probe_session(&self, native_session_id: &str) -> Result<SessionSnapshot, ()> {
        // read_snapshot verifies both id and harness through the configured,
        // account-pinned AHAP transport. No create or send is performed.
        self.read_snapshot(&SessionAddress {
            instance: self.instance.clone(),
            native_session_id: native_session_id.to_owned(),
        })
        .map_err(|_| ())
    }
}

// Keep the shared recovery owner on the existing AHAP wrapper. ChatGPT has a
// typed current-branch failure read; Z.ai exposes its structured limitation.
impl RecoveryControl for AhapOpenCode {
    fn harness(&self) -> &'static str {
        match self.policy.harness.as_str() {
            "chatgpt" => "chatgpt",
            "zai" => "zai",
            "opencode" => "opencode",
            _ => "unknown",
        }
    }

    fn instance(&self) -> &InstanceRef {
        &self.instance
    }

    fn mode(&self) -> SendMode {
        SendMode::Queue
    }

    fn read_boundary(
        &self,
        target: &SessionAddress,
    ) -> Result<Option<RecoveryBoundary>, ReadError> {
        if !self.matches(target) {
            return Err(ReadError("invalid AHAP recovery target".into()));
        }
        // A successful ordinary snapshot is not proof of a failed turn. In
        // particular, don't treat idle/unknown activity or assistant text as
        // a terminal failure.
        if self.native_browser() {
            let snapshot = self.read_snapshot(target)?;
            if snapshot.human_stop || snapshot.activity != SessionActivity::Idle {
                return Ok(None);
            }
            let evidence = self.raw_call(
                "getRecoveryBoundary",
                json!({"id": target.native_session_id}),
            )?;
            if evidence.is_null() {
                return Ok(None);
            }
            if evidence["id"].as_str() != Some(target.native_session_id.as_str())
                || evidence["status"].as_str() != Some("failed")
                || evidence["turnId"]
                    .as_str()
                    .is_none_or(|id| !valid_native_id(id))
                || evidence["inputItemId"]
                    .as_str()
                    .is_none_or(|id| !valid_native_id(id))
            {
                return Err(ReadError("invalid AHAP typed recovery boundary".into()));
            }
            let timestamp = evidence["startedAtMs"]
                .as_u64()
                .ok_or_else(|| ReadError("AHAP recovery boundary timestamp unavailable".into()))?;
            return Ok(Some(RecoveryBoundary {
                turn_id: evidence["turnId"].as_str().unwrap().to_owned(),
                input_item_id: evidence["inputItemId"].as_str().unwrap().to_owned(),
                cwd: self.cwd.to_string_lossy().into_owned(),
                provider: self.policy.harness.clone(),
                model: None,
                started_at_ms: timestamp,
                failure: crate::domain::recovery::RecoveryFailure::Retryable,
                ancestors: vec![],
            }));
        }
        let session = self.raw_call("getSession", json!({"id": target.native_session_id}))?;
        if session.get("id").and_then(Value::as_str) != Some(target.native_session_id.as_str())
            || session.get("harness").and_then(Value::as_str) != Some(self.policy.harness.as_str())
        {
            return Err(ReadError("AHAP recovery session identity mismatch".into()));
        }
        Ok(None)
    }

    fn quota(&self, _provider: &str, _cwd: &str, _reserve: u8) -> Option<bool> {
        None
    }

    fn credential(&self, _provider: &str, _model: &str, _cwd: &str) -> Option<RecoveryCredential> {
        None
    }

    fn same_route_retry(
        &self,
        _target: &SessionAddress,
        _boundary: &RecoveryBoundary,
    ) -> SameRouteRetry {
        SameRouteRetry::Hold
    }

    fn supports_alternate(
        &self,
        _target: &SessionAddress,
        _boundary: &RecoveryBoundary,
        _route: &RecoveryRoute,
    ) -> bool {
        false
    }

    fn submit(
        &self,
        target: &SessionAddress,
        boundary: &RecoveryBoundary,
        route: &RecoveryRoute,
        permit: RecoveryPermit<'_>,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        let refuse = || SubmitError::DefinitelyNotSent {
            reason: "The browser recovery target or latest failed input changed".into(),
        };
        if !self.guarded_recovery_supported()
            || !self.matches(target)
            || route.provider != boundary.provider
            || route.provider != self.policy.harness
            || route.model != boundary.model
            || message.trim().is_empty()
            || !valid_native_id(&key.0)
            || self.read_boundary(target).map_err(|_| refuse())?.as_ref() != Some(boundary)
            || !(permit.still_allowed)()
        {
            return Err(refuse());
        }
        let guard = RecoveryInput {
            turn_id: boundary.turn_id.clone(),
            input_item_id: boundary.input_item_id.clone(),
        };
        let options =
            json!({"message":message,"queue":true,"activeTurnOnly":false,"inputId":key.0});
        self.send_message(target.clone(), options, key, Some(&guard))
    }

    fn receipt_id<'a>(&self, boundary: &'a RecoveryBoundary) -> Cow<'a, str> {
        Cow::Owned(ReceiptReference::Message(boundary.input_item_id.clone()).encode())
    }
}

impl RecoveryListing for AhapOpenCode {
    fn list_recent(&self, cursor: Option<&str>, limit: u32) -> Result<RecoveryPage, ReadError> {
        if cursor.is_some() || !(1..=32).contains(&limit) {
            return Err(ReadError("invalid AHAP recovery listing page".into()));
        }
        // Browser adapters do not expose trustworthy chronological session
        // metadata yet. An empty terminal page must not imply absence.
        Ok(RecoveryPage {
            sessions: Vec::new(),
            next_cursor: None,
        })
    }

    fn confirms_absence(&self, _native_id: &str) -> bool {
        false
    }
}
impl AhapOpenCode {
    pub fn new(
        client: Arc<AhapClient>,
        instance: InstanceRef,
        cwd: PathBuf,
        name: String,
    ) -> Result<Self, RegistryUnavailable> {
        Self::new_with_policy(
            client,
            instance,
            cwd,
            name,
            AhapPortPolicy {
                harness: "opencode".into(),
                initial_delivery_mode: SendMode::Start,
            },
        )
    }

    pub fn new_with_policy(
        client: Arc<AhapClient>,
        instance: InstanceRef,
        cwd: PathBuf,
        name: String,
        policy: AhapPortPolicy,
    ) -> Result<Self, RegistryUnavailable> {
        if client.instance_id() != instance.instance_id
            || client.harness() != policy.harness
            || policy.harness.is_empty()
            || !matches!(
                policy.initial_delivery_mode,
                SendMode::Start | SendMode::Queue
            )
            || !cwd.is_absolute()
            || name.trim().is_empty()
        {
            return Err(RegistryUnavailable);
        }
        Ok(Self {
            client,
            instance,
            cwd,
            name,
            policy,
            automatic_delivery: false,
        })
    }
    /// Unmodified initialize capabilities from this exact configured instance.
    pub fn workspace(&self) -> &std::path::Path {
        &self.cwd
    }

    pub fn capabilities(&self) -> &Value {
        self.client.capabilities()
    }

    fn native_browser(&self) -> bool {
        matches!(self.policy.harness.as_str(), "chatgpt" | "deepseek" | "zai")
            && matches!(
                self.capabilities()["nativeProtocol"].as_str(),
                Some("direct-cdp" | "herder-extension" | "bezbrowser")
            )
    }

    pub fn guarded_recovery_supported(&self) -> bool {
        self.native_browser()
            && self
                .capabilities()
                .pointer("/browserFeatures/guardedRecovery")
                == Some(&Value::Bool(true))
            && self.client.supports("getRecoveryBoundary")
            && self.mutation_ready()
    }

    /// Invoke only a method advertised by the existing TypeScript port.
    /// No retries, inferred completeness, or native protocol implementation.
    pub fn raw_call(&self, method: &str, params: Value) -> Result<Value, ReadError> {
        if !self.client.supports(method) {
            return Err(ReadError(format!("AHAP method not advertised: {method}")));
        }
        self.client
            .call(method, params)
            .map_err(|_| ReadError(format!("AHAP {method} unavailable")))
    }

    pub fn list_sessions(&self, options: Value) -> Result<Value, ReadError> {
        self.raw_call("listSessions", json!({"options": options}))
    }

    pub fn list_projects(&self) -> Result<Value, ReadError> {
        self.raw_call("listProjects", json!({}))
    }

    /// Preserve bytes_base64, complete, source, timestampCoverage and limitations.
    /// In particular, a message tail is never substituted for a raw transcript.
    pub fn raw_transcript(&self, address: &SessionAddress) -> Result<Value, ReadError> {
        if !self.matches(address) {
            return Err(ReadError("invalid AHAP session".into()));
        }
        self.raw_call("getRawTranscript", json!({"id": address.native_session_id}))
    }

    /// Confirm a lifecycle callback against the current native session snapshot.
    /// The callback's event_id is treated as a claimed native turn ID, never as
    /// proof by itself. Only an exact current turn with terminal `completed`
    /// status is accepted; idle, failed, stale, absent or mismatched evidence is
    /// a refusal.
    pub fn confirms_completed_turn(
        &self,
        address: &SessionAddress,
        event_id: &str,
    ) -> Result<bool, ReadError> {
        if !self.matches(address) || !valid_native_id(event_id) {
            return Ok(false);
        }
        if self.policy.harness == "chatgpt" && self.native_browser() {
            return Ok(chatgpt_turn::read(self, address)?.is_some_and(|turn| {
                turn.turn_id == event_id
                    && turn.status == crate::application::scoped_stop::wait_automation::NativeTurnStatus::Completed
            }));
        }
        let session = self.raw_call("getSession", json!({"id": address.native_session_id}))?;
        Ok(exact_completed_turn(
            &session,
            &address.native_session_id,
            &self.policy.harness,
            event_id,
        ))
    }

    /// Automatic delivery requires the explicit, verified synthetic queue seam.
    /// The manual adapter keeps its existing prompt/queue/steer contract.
    pub fn for_automatic_continuation(&self) -> Self {
        let mut adapter = self.clone();
        adapter.automatic_delivery = self.policy.harness == "opencode";
        adapter
    }

    /// A missing marker or an ordinary Queue mode is not positive proof.
    pub fn automatic_continuation_supported(&self) -> bool {
        automatic_continuation_supported(&self.policy.harness, self.capabilities())
    }

    fn advertises_mode(&self, mode: &str) -> bool {
        self.capabilities()
            .get("deliveryModes")
            .and_then(Value::as_array)
            .is_some_and(|modes| modes.iter().any(|value| value.as_str() == Some(mode)))
    }

    fn mutation_ready(&self) -> bool {
        ["init", "sendMessage", "getSession", "getSessionMessages"]
            .iter()
            .all(|method| self.client.supports(method))
    }

    fn read_snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        if !self.matches(target) {
            return Err(ReadError("wrong instance".into()));
        }
        let cold_queue = self.policy.harness == "zcode"
            && self.automatic_continuation_supported()
            && self.client.supports("getQueuedContinuationState");
        let result = self.raw_call(
            if cold_queue {
                "getQueuedContinuationState"
            } else {
                "getSession"
            },
            json!({"id":target.native_session_id}),
        )?;
        if result.get("id").and_then(Value::as_str) != Some(target.native_session_id.as_str())
            || result.get("harness").and_then(Value::as_str) != Some(self.policy.harness.as_str())
        {
            return Err(ReadError("AHAP session identity mismatch".into()));
        }
        let status = result.get("status").and_then(Value::as_str);
        let cold_preparable =
            cold_queue && zcode_cold_preparable(&result, &target.native_session_id);
        // An unloaded catalog status is not an observed user stop when the
        // exact current cold-continuation proof is present. Explicit stop
        // evidence and cancelled native turns still take precedence.
        let human_stop = (status == Some("stopped") && !cold_preparable)
            || (cold_queue
                && result
                    .pointer("/meta/nativeLastTurn/cancelledByUser")
                    .and_then(Value::as_bool)
                    == Some(true))
            || ["/humanStop", "/meta/humanStop", "/meta/automationStop"]
                .iter()
                .any(|path| result.pointer(path).and_then(Value::as_bool) == Some(true))
            || result
                .pointer("/meta/automationStop")
                .is_some_and(Value::is_object);
        let unloaded_zcode = self.policy.harness == "zcode"
            && result
                .pointer("/meta/nativeLoaded")
                .and_then(Value::as_bool)
                == Some(false);
        let observed_status = if unloaded_zcode
            || result
                .pointer("/meta/nativeStateObserved")
                .and_then(Value::as_bool)
                == Some(false)
        {
            None
        } else {
            status
        };
        let activity = if cold_preparable {
            SessionActivity::ColdPreparable
        } else {
            match observed_status {
                Some("idle") => SessionActivity::Idle,
                Some("running" | "busy") if self.client.supports("getCoordinationActiveTurnId") => {
                    match self
                        .raw_call(
                            "getCoordinationActiveTurnId",
                            json!({"id":target.native_session_id}),
                        )?
                        .as_str()
                        .filter(|id| valid_native_id(id))
                    {
                        Some(id) => SessionActivity::Busy {
                            turn_id: id.to_owned(),
                        },
                        None => SessionActivity::Unknown,
                    }
                }
                _ => SessionActivity::Unknown,
            }
        };
        let modes = self
            .capabilities()
            .get("deliveryModes")
            .and_then(Value::as_array);
        let capabilities = [
            ("start", "sync", "deliver.start"),
            ("queue", "queue", "deliver.queue"),
            ("current", "steer", "deliver.current"),
        ]
        .into_iter()
        .map(|(mode, legacy_mode, name)| Capability {
            name: name.into(),
            version: CapabilityVersion {
                adapter_version: "legacy-ahap-0.1".into(),
                capability_version: "1".into(),
            },
            supported: match modes {
                Some(_) if self.advertises_mode(mode) || self.advertises_mode(legacy_mode) => {
                    Support::Supported
                }
                Some(_) => Support::Unsupported,
                None => Support::Unknown,
            },
            available: if self.mutation_ready() {
                Availability::Available
            } else {
                Availability::Unavailable
            },
            authorized: Authorization::Authorized,
        })
        .collect();
        Ok(SessionSnapshot {
            address: target.clone(),
            human_stop,
            activity,
            capabilities,
        })
    }

    fn matches(&self, a: &SessionAddress) -> bool {
        a.instance == self.instance && valid_native_id(&a.native_session_id)
    }
    pub fn messages(&self, a: &SessionAddress, limit: u32) -> Result<Value, ReadError> {
        if !self.matches(a) || !(1..=200).contains(&limit) {
            return Err(ReadError("invalid AHAP session".into()));
        }
        let result = self.raw_call(
            "getSessionMessages",
            json!({"id":a.native_session_id,"limit":limit}),
        )?;
        if !result.is_array() {
            return Err(ReadError("AHAP messages incomplete or unavailable".into()));
        }
        Ok(result)
    }

    pub fn attachment(
        &self,
        address: &SessionAddress,
        message: &str,
        file: &str,
    ) -> Result<super::browser::BrowserAttachment, ReadError> {
        if !self.matches(address) || !valid_native_id(message) || !valid_native_id(file) {
            return Err(ReadError("invalid attachment address".into()));
        }
        let result = self.raw_call(
            "getMessageAttachment",
            json!({"id":address.native_session_id,"messageId":message,"attachmentId":file}),
        )?;
        let Value::Object(mut fields) = result else {
            return Err(ReadError("invalid attachment result".into()));
        };
        for (key, expected) in [
            ("sessionId", address.native_session_id.as_str()),
            ("messageId", message),
            ("attachmentId", file),
        ] {
            if fields.remove(key).as_ref().and_then(Value::as_str) != Some(expected) {
                return Err(ReadError("attachment address mismatch".into()));
            }
        }
        let data: super::browser::BrowserAttachment = serde_json::from_value(Value::Object(fields))
            .map_err(|_| ReadError("invalid attachment data".into()))?;
        data.validate().map_err(|e| ReadError(e.into()))?;
        Ok(data)
    }
}

impl crate::application::scoped_stop::wait_automation::NativeTurnReader for AhapOpenCode {
    fn current_turn(
        &self,
        target: &SessionAddress,
    ) -> Result<Option<crate::application::scoped_stop::wait_automation::NativeTurn>, ReadError>
    {
        use crate::application::scoped_stop::wait_automation::{NativeTurnStatus, native_turn};
        if !self.matches(target) {
            return Err(ReadError("wrong instance".into()));
        }
        if self.policy.harness == "chatgpt" && self.native_browser() {
            return chatgpt_turn::read(self, target);
        }
        let session = self.raw_call("getSession", json!({"id":target.native_session_id}))?;
        if !exact_native_session(&session, &target.native_session_id, &self.policy.harness) {
            return Ok(None);
        }
        let busy = matches!(
            session.get("status").and_then(Value::as_str),
            Some("running" | "busy")
        );
        if busy && self.client.supports("getCoordinationActiveTurnId") {
            let active = self.raw_call(
                "getCoordinationActiveTurnId",
                json!({"id":target.native_session_id}),
            )?;
            return Ok(active.as_str().and_then(|id| native_turn(id, "running")));
        }
        let turn = exact_native_turn(&session, &target.native_session_id, &self.policy.harness);
        Ok(turn.filter(|turn| {
            if busy {
                turn.status == NativeTurnStatus::Running
            } else {
                turn.status.terminal()
            }
        }))
    }
    fn observed_turn(
        &self,
        target: &SessionAddress,
        turn_id: &str,
    ) -> Result<Option<crate::application::scoped_stop::wait_automation::NativeTurn>, ReadError>
    {
        if !self.matches(target) || !valid_native_id(turn_id) {
            return Ok(None);
        }
        if self.policy.harness == "chatgpt" && self.native_browser() {
            return Ok(chatgpt_turn::read(self, target)?.filter(|turn| turn.turn_id == turn_id));
        }
        let session = self.raw_call("getSession", json!({"id":target.native_session_id}))?;
        Ok(
            exact_native_turn(&session, &target.native_session_id, &self.policy.harness)
                .filter(|t| t.turn_id == turn_id),
        )
    }
}
fn exact_native_session(session: &Value, session_id: &str, harness: &str) -> bool {
    session.get("id").and_then(Value::as_str) == Some(session_id)
        && session.get("harness").and_then(Value::as_str) == Some(harness)
        && session
            .pointer("/meta/nativeSessionId")
            .and_then(Value::as_str)
            .is_none_or(|id| id == session_id)
        && session
            .pointer("/meta/nativeStateObserved")
            .and_then(Value::as_bool)
            != Some(false)
        && session
            .pointer("/meta/nativeTurnStateUnavailable")
            .and_then(Value::as_bool)
            != Some(true)
}
fn exact_native_turn(
    session: &Value,
    session_id: &str,
    harness: &str,
) -> Option<crate::application::scoped_stop::wait_automation::NativeTurn> {
    if !exact_native_session(session, session_id, harness) {
        return None;
    }
    let projected = session.pointer("/meta/nativeLastTurn");
    let root = session.get("nativeLastTurn");
    if projected.is_some() && root.is_some() && projected != root {
        return None;
    }
    let turn = projected.or(root)?;
    crate::application::scoped_stop::wait_automation::native_turn(
        turn.get("turnId")?.as_str()?,
        turn.get("status")?.as_str()?,
    )
}

impl crate::application::scoped_stop::automation::CompletedTurnReader for AhapOpenCode {
    fn confirms_completed_turn(
        &self,
        target: &crate::domain::address::SessionAddress,
        event_id: &str,
    ) -> Result<bool, ReadError> {
        AhapOpenCode::confirms_completed_turn(self, target, event_id)
    }
}
fn exact_completed_turn(session: &Value, session_id: &str, harness: &str, event_id: &str) -> bool {
    if session.get("id").and_then(Value::as_str) != Some(session_id)
        || session.get("harness").and_then(Value::as_str) != Some(harness)
        || session
            .pointer("/meta/nativeStateObserved")
            .and_then(Value::as_bool)
            == Some(false)
        || session
            .pointer("/meta/nativeTurnStateUnavailable")
            .and_then(Value::as_bool)
            == Some(true)
    {
        return false;
    }
    let turn = session
        .pointer("/meta/nativeLastTurn")
        .or_else(|| session.get("nativeLastTurn"));
    turn.is_some_and(|turn| {
        turn.get("turnId").and_then(Value::as_str) == Some(event_id)
            && turn.get("status").and_then(Value::as_str) == Some("completed")
    })
}
fn valid_native_id(v: &str) -> bool {
    !v.is_empty() && v.len() <= 4096 && !v.chars().any(char::is_control)
}

/// Only the verified native synthetic projection can confirm automatic input.
fn is_opencode_synthetic_input(row: &Value, session: &str) -> bool {
    if row.get("role").and_then(Value::as_str) != Some("system")
        || row.get("nativeInputType").and_then(Value::as_str) != Some("synthetic")
        || row.get("sessionId").and_then(Value::as_str) != Some(session)
    {
        return false;
    }
    let Some(key) = row
        .get("inputId")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
    else {
        return false;
    };
    let binding = serde_json::to_vec(&("herder-opencode-synthetic-queue-v1", session, key))
        .expect("string binding");
    let digest = Sha256::digest(binding)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let expected = format!("msg_herderauto{digest}");
    row.get("id").and_then(Value::as_str) == Some(expected.as_str())
        && row.get("nativeMessageId").and_then(Value::as_str) == Some(expected.as_str())
}

/// Positive evidence comes from native message fields, never a synthesized
/// display ID or prompt text. Prefixes are the exact ZCode automation mapping;
/// they are compared to observed native anchors, not stripped from caller IDs.
fn recovered_message_id(
    messages: &Value,
    session: &str,
    key: &str,
    harness: &str,
) -> Option<String> {
    if !valid_native_id(session) || !valid_native_id(key) {
        return None;
    }
    let mut accepted = vec![key.to_owned()];
    let mut automation_anchors = Vec::new();
    if harness == "zcode" {
        // The legacy writer's prefix mapping is not injective for caller keys
        // already in the native namespace. Such old requests stay UNKNOWN.
        if key.starts_with("agent-herder:auto:") || key.starts_with("queue_agent-herder:auto:") {
            return None;
        }
        let automation = format!("agent-herder:auto:{key}");
        automation_anchors.push(format!("queue_{automation}"));
        automation_anchors.push(automation);
        accepted.extend(automation_anchors.iter().cloned());
    }
    let rows = messages.as_array()?;
    if rows.len() > 200 {
        return None;
    }
    let correlated = |value: &Value| {
        value
            .as_str()
            .is_some_and(|id| accepted.iter().any(|expected| expected == id))
    };
    let candidates: Vec<_> = rows
        .iter()
        .filter(|row| {
            ["sourceCommandId", "inputId"]
                .iter()
                .any(|field| row.get(*field).is_some_and(&correlated))
        })
        .collect();
    if candidates.len() != 1 {
        return None;
    }
    let row = candidates[0];
    // OpenCode recovery must use the native record's session binding; the
    // requested SessionAddress cannot be substituted as positive evidence.
    if !(row.get("role").and_then(Value::as_str) == Some("user")
        || harness == "opencode" && is_opencode_synthetic_input(row, session))
        || (harness == "opencode" && row.get("sessionId").and_then(Value::as_str) != Some(session))
        || (harness != "opencode"
            && row
                .get("sessionId")
                .is_some_and(|id| id.as_str() != Some(session)))
        || harness == "zcode"
            && !row
                .get("sourceCommandId")
                .and_then(Value::as_str)
                .is_some_and(|id| automation_anchors.iter().any(|anchor| anchor == id))
        || ["sourceCommandId", "inputId"]
            .iter()
            .any(|field| row.get(*field).is_some_and(|value| !correlated(value)))
    {
        return None;
    }
    let native_id = row.get("nativeMessageId").and_then(Value::as_str)?;
    if !valid_native_id(native_id) || row.get("id").and_then(Value::as_str) != Some(native_id) {
        return None;
    }
    Some(native_id.to_owned())
}
// This is an internal opaque reference, never a native user-message ID.
// Encode both kinds so a native ID resembling this prefix is still unambiguous.
const RECEIPT_PREFIX: &str = "ahap-receipt:v1:";
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(
    tag = "kind",
    content = "native_id",
    rename_all = "snake_case",
    deny_unknown_fields
)]
enum ReceiptReference {
    Message(String),
    Turn(String),
}
impl ReceiptReference {
    fn encode(&self) -> String {
        format!(
            "{RECEIPT_PREFIX}{}",
            serde_json::to_string(self).expect("string receipt")
        )
    }
    fn decode(value: &str) -> Result<Self, ReadError> {
        let reference = if let Some(json) = value.strip_prefix(RECEIPT_PREFIX) {
            if json.len() > 32768 {
                return Err(ReadError("invalid receipt".into()));
            }
            serde_json::from_str(json)
                .map_err(|_| ReadError("invalid typed AHAP receipt".into()))?
        } else {
            // Receipts persisted by the earlier message-only port remain readable.
            Self::Message(value.into())
        };
        let (Self::Message(id) | Self::Turn(id)) = &reference;
        if !valid_native_id(id) {
            return Err(ReadError("invalid native receipt ID".into()));
        }
        Ok(reference)
    }
}
/// Decode a stored AHAP message receipt for exact native input observation.
/// A turn receipt is distinct and must not be used as a message identifier.
pub fn native_message_id_from_receipt(value: &str) -> Result<String, ReadError> {
    match ReceiptReference::decode(value)? {
        ReceiptReference::Message(id) => Ok(id),
        ReceiptReference::Turn(_) => Err(ReadError("AHAP receipt is not a native message".into())),
    }
}

pub(crate) fn completion_event_id_from_receipt(value: &str) -> Result<String, ReadError> {
    let (ReceiptReference::Message(id) | ReceiptReference::Turn(id)) =
        ReceiptReference::decode(value)?;
    Ok(id)
}

fn transport_failure(e: AhapError) -> SubmitError {
    match e {
        AhapError::BrowserSendUnconfirmed(diagnostic) => {
            SubmitError::BrowserOutcomeUnknown(diagnostic)
        }
        AhapError::CodexInvalidCreateOptions => SubmitError::DefinitelyNotSent {
            reason: "invalid target directory or Codex settings".into(),
        },
        AhapError::CodexCreateQuotaNotSubmitted => SubmitError::DefinitelyNotSent {
            reason: "Codex quota guard rejected thread/start before native submission".into(),
        },
        AhapError::BeforeSend
        | AhapError::Unavailable
        | AhapError::Unsupported
        | AhapError::InvalidConfig => SubmitError::DefinitelyNotSent {
            reason: "AHAP request not sent".into(),
        },
        _ => SubmitError::OutcomeUnknown {
            receipt: None,
            reason: "AHAP operation outcome unknown".into(),
        },
    }
}
impl BoundedFreshRootCreate for AhapOpenCode {
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }
    fn initial_delivery_mode(&self) -> SendMode {
        self.policy.initial_delivery_mode
    }
    fn create_root_bounded(&self, key: &str, prompt: &str) -> Result<SessionAddress, SubmitError> {
        self.create_root_with_options(key, prompt, &Default::default())
    }
    fn create_root_with_options(
        &self,
        key: &str,
        _prompt: &str,
        options: &crate::application::scoped_stop::CodexCreateOptions,
    ) -> Result<SessionAddress, SubmitError> {
        if !self.mutation_ready() || !self.client.supports("createSession") || !valid_native_id(key)
        {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "invalid request key".into(),
            });
        }
        let mut native = json!({"name":options.name.as_ref().unwrap_or(&self.name), "cwd":options.cwd.as_deref().map(std::path::Path::new).unwrap_or(self.cwd.as_path())});
        if self.policy.harness == "opencode"
            && options.model.is_some()
            && self.capabilities()["nativeProtocol"].as_str() != Some("v2")
        {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "OpenCode v22 cannot bind an explicit model".into(),
            });
        }
        if self.policy.harness == "opencode"
            && options.model.as_deref().is_some_and(|model| {
                !model
                    .split_once('/')
                    .is_some_and(|(provider, model)| !provider.is_empty() && !model.is_empty())
            })
        {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "OpenCode model must use provider/model".into(),
            });
        }
        let extended = options.name.is_none() && *options != Default::default()
            || options.model.is_some()
            || options.reasoning_effort.is_some()
            || options.service_tier.is_some();
        let method = if self.policy.harness == "codex" && extended {
            if self.policy.harness != "codex" || !self.client.supports("createSessionWithOptions") {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "Codex executor lacks create options support".into(),
                });
            }
            if let Some(v) = &options.model {
                native["model"] = json!(v);
            }
            if let Some(v) = &options.cwd {
                native["cwd"] = json!(v);
            }
            if let Some(v) = &options.reasoning_effort {
                native["reasoningEffort"] = json!(v);
            }
            if let Some(v) = &options.service_tier {
                native["serviceTier"] = json!(v);
            }
            "createSessionWithOptions"
        } else {
            if options.reasoning_effort.is_some() || options.service_tier.is_some() {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "OpenCode executor lacks turn settings support".into(),
                });
            }
            if let Some(v) = &options.model {
                native["model"] = json!(v);
            }
            "createSession"
        };
        let result = self
            .client
            .call(method, json!({"options":native}))
            .map_err(transport_failure)?;
        let id = result
            .get("id")
            .and_then(Value::as_str)
            .filter(|v| valid_native_id(v));
        if result.get("harness").and_then(Value::as_str) != Some(self.policy.harness.as_str())
            || id.is_none()
        {
            return Err(SubmitError::OutcomeUnknown {
                receipt: None,
                reason: "invalid AHAP create receipt".into(),
            });
        }
        Ok(SessionAddress {
            instance: self.instance.clone(),
            native_session_id: id.unwrap().into(),
        })
    }
}
impl BoundedNativeHandoff for AhapOpenCode {
    fn preferred_delivery_mode(&self) -> Option<SendMode> {
        Some(self.policy.initial_delivery_mode)
    }
    /// The AHAP Codex port carries the per-turn model and reasoning effort in
    /// its sendMessage options. Other harnesses have no such contract.
    fn codex_turn_settings(&self) -> bool {
        self.policy.harness == "codex" && self.mutation_ready()
    }
    fn current_turn_settings(
        &self,
        address: &SessionAddress,
    ) -> Result<crate::domain::turn_settings::TurnSettings, SubmitError> {
        use crate::domain::turn_settings::TurnSettings;
        if self.policy.harness != "codex" || !self.matches(address) {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "Codex turn settings unavailable".into(),
            });
        }
        let session = self
            .raw_call("getSession", json!({"id":address.native_session_id}))
            .map_err(|_| SubmitError::DefinitelyNotSent {
                reason: "Codex session settings unavailable".into(),
            })?;
        Ok(TurnSettings {
            model: session
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_owned),
            reasoning_effort: session
                .get("reasoningEffort")
                .and_then(Value::as_str)
                .map(str::to_owned),
            service_tier: session
                .get("serviceTier")
                .and_then(Value::as_str)
                .map(str::to_owned),
            output_schema: None,
        })
    }
    fn requires_attachment_caption(&self) -> bool {
        self.capabilities()
            .pointer("/browserFeatures/attachmentCaptionRequired")
            .and_then(Value::as_bool)
            == Some(true)
    }

    fn supports_attachments(&self) -> bool {
        let caps = self.capabilities();
        self.native_browser()
            && self.mutation_ready()
            && caps
                .pointer("/browserFeatures/attachments")
                .and_then(Value::as_bool)
                == Some(true)
    }

    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.submit_bounded_payload(plan, message.into(), key)
    }

    fn submit_bounded_payload(
        &self,
        plan: DispatchPlan,
        payload: SendPayload<'_>,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        if !self.mutation_ready()
            || !self.matches(&plan.target)
            || payload.is_empty()
            || self.check_attachment_support(payload).is_err()
            || !valid_native_id(&key.0)
        {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "invalid AHAP delivery request".into(),
            });
        }
        if self.automatic_delivery
            && (plan.mode != SendMode::Queue || !self.automatic_continuation_supported())
        {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "verified OpenCode automatic queue admission unavailable".into(),
            });
        }
        // Recheck native status and declared modes; the scoped core owns the
        // durable HumanStop/intent ledger, and the TS port owns native admission.
        let snapshot =
            self.read_snapshot(&plan.target)
                .map_err(|_| SubmitError::DefinitelyNotSent {
                    reason: "AHAP pre-admission snapshot unavailable".into(),
                })?;
        let checked = crate::domain::adapter::decide_send(
            &snapshot,
            &crate::domain::adapter::SendCommand { mode: plan.mode },
        )
        .map_err(|_| SubmitError::DefinitelyNotSent {
            reason: "AHAP mode, activity or stop guard rejected delivery".into(),
        })?;
        if checked.expected_turn != plan.expected_turn {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "AHAP native turn changed".into(),
            });
        }
        let message = payload.text;
        let mut options = match plan.mode {
            // The TS "sync" mode starts an idle session without the special
            // fresh-only OpenCode start flag. It is an explicit wire mapping.
            SendMode::Start if self.advertises_mode("sync") => {
                json!({"message":message,"queue":false,"activeTurnOnly":false,"inputId":key.0})
            }
            SendMode::Start => {
                json!({"message":message,"queue":false,"start":true,"activeTurnOnly":false,"inputId":key.0})
            }
            SendMode::Queue => {
                json!({"message":message,"queue":true,"activeTurnOnly":false,"inputId":key.0})
            }
            SendMode::Current => {
                json!({"message":message,"queue":false,"steer":true,"activeTurnOnly":true,"inputId":key.0})
            }
        };
        if !payload.attachments().is_empty() {
            options["attachments"] = json!(payload.attachments());
        }
        // The decided Codex settings travel with the turn. The model of an
        // existing session is fixed at creation, so a different model is
        // refused instead of being silently dropped.
        if let Some(decided) = payload.decided() {
            if let Some(model) = decided.model.as_ref() {
                let current = self
                    .current_turn_settings(&plan.target)
                    .ok()
                    .and_then(|settings| settings.model);
                if current.as_deref().is_some_and(|current| current != model) {
                    return Err(SubmitError::DefinitelyNotSent {
                        reason: "the session model is fixed at creation; create a new session for another model"
                            .into(),
                    });
                }
                options["model"] = json!(model);
            }
            if let Some(effort) = decided.reasoning_effort.as_ref() {
                options["reasoningEffort"] = json!(effort);
            }
            if let Some(tier) = decided.service_tier.as_ref() {
                options["serviceTier"] = json!(tier);
            }
        }
        if let Some(turn) = &plan.expected_turn {
            options["expectedTurnId"] = json!(turn);
        }
        if self.automatic_delivery {
            options["origin"] = json!("automation");
        }
        self.send_message(plan.target, options, key, None)
    }
}
impl AhapOpenCode {
    fn send_message(
        &self,
        target: SessionAddress,
        options: Value,
        key: &RequestKey,
        recovery: Option<&RecoveryInput>,
    ) -> Result<Admission, SubmitError> {
        let mut params = json!({"id":target.native_session_id,"options":options});
        if let Some(guard) = recovery {
            params["expectedRecovery"] = json!(guard);
        }
        let result = self
            .client
            .call("sendMessage", params)
            .map_err(transport_failure)?;
        let admitted = result.get("admitted").and_then(Value::as_bool) == Some(true)
            || matches!(
                result.get("admission").and_then(Value::as_str),
                Some("accepted" | "pending")
            )
            || result
                .get("nativeInputMessageId")
                .and_then(Value::as_str)
                .is_some();
        let unknown = result.get("admissionUnknown").and_then(Value::as_bool) == Some(true)
            || result.get("admission").and_then(Value::as_str) == Some("unknown");
        let correlated = result
            .get("inputId")
            .map_or(recovery.is_none(), |v| v.as_str() == Some(key.0.as_str()))
            && result.get("sessionId").map_or(recovery.is_none(), |v| {
                v.as_str() == Some(target.native_session_id.as_str())
            })
            && result.get("harness").map_or(recovery.is_none(), |v| {
                v.as_str() == Some(self.policy.harness.as_str())
            });
        if correlated
            && !admitted
            && !unknown
            && (result.get("notSubmitted").and_then(Value::as_bool) == Some(true)
                || result.get("admission").and_then(Value::as_str) == Some("not_submitted"))
        {
            return Err(SubmitError::DefinitelyNotSent {
                reason: result
                    .get("reason")
                    .and_then(Value::as_str)
                    .and_then(crate::adapters::browser::BrowserSubmitReason::parse)
                    .map(|reason| reason.as_str())
                    .unwrap_or("native_adapter_refused")
                    .into(),
            });
        }
        let id = result
            .get("nativeInputMessageId")
            .and_then(Value::as_str)
            .filter(|s| {
                valid_native_id(s)
                    && recovery.is_none_or(|guard| *s != guard.input_item_id && *s != guard.turn_id)
            })
            .map(|id| ReceiptReference::Message(id.into()).encode())
            .or_else(|| {
                // A turn ID without explicit admission is not evidence of a send.
                (recovery.is_none()
                    && result.get("admitted").and_then(Value::as_bool) == Some(true)
                    && result.get("admissionKind").and_then(Value::as_str)
                        != Some("current_turn_context"))
                .then(|| {
                    result
                        .get("turnId")
                        .and_then(Value::as_str)
                        .filter(|id| valid_native_id(id))
                        .map(|id| ReceiptReference::Turn(id.into()).encode())
                })
                .flatten()
            });
        let conflicting = result.get("notSubmitted").and_then(Value::as_bool) == Some(true)
            || result.get("admission").and_then(Value::as_str) == Some("not_submitted")
            || result.get("ok").and_then(Value::as_bool) == Some(false)
            || result.get("admitted").and_then(Value::as_bool) == Some(false)
            || !correlated;
        if !admitted || unknown || conflicting || id.is_none() {
            return Err(SubmitError::OutcomeUnknown {
                receipt: id.filter(|_| correlated).map(|native_id| NativeReceipt {
                    target: target.clone(),
                    native_id,
                }),
                reason: "native input receipt unavailable or invalid".into(),
            });
        }
        Ok(Admission {
            receipt: NativeReceipt {
                target,
                native_id: id.unwrap(),
            },
        })
    }
}
impl NativeSessionReader for AhapOpenCode {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        self.read_snapshot(target)
    }
    async fn recover_admission(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        if !self.matches(target) || !valid_native_id(&key.0) {
            return Err(ReadError("invalid admission recovery binding".into()));
        }
        let messages = admission_readback::read_messages(self, target, key)?;
        Ok(recovered_message_id(
            &messages,
            &target.native_session_id,
            &key.0,
            &self.policy.harness,
        )
        .map(|id| NativeReceipt {
            target: target.clone(),
            native_id: ReceiptReference::Message(id).encode(),
        }))
    }
    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        if !self.matches(&receipt.target) {
            return Err(ReadError("invalid receipt".into()));
        }
        let message_id = match ReceiptReference::decode(&receipt.native_id)? {
            ReceiptReference::Message(id) => id,
            ReceiptReference::Turn(id) => {
                let session =
                    self.raw_call("getSession", json!({"id":receipt.target.native_session_id}))?;
                if session.get("id").and_then(Value::as_str)
                    != Some(receipt.target.native_session_id.as_str())
                    || session.get("harness").and_then(Value::as_str)
                        != Some(self.policy.harness.as_str())
                {
                    return Err(ReadError("AHAP session identity mismatch".into()));
                }
                let turn = session
                    .pointer("/meta/nativeLastTurn")
                    .or_else(|| session.get("nativeLastTurn"));
                let exact = session
                    .pointer("/meta/nativeStateObserved")
                    .and_then(Value::as_bool)
                    != Some(false)
                    && turn.and_then(|t| t.get("turnId")).and_then(Value::as_str)
                        == Some(id.as_str());
                // This confirms native admission only, not turn/task completion.
                return Ok(if exact {
                    Observation::Confirmed {
                        receipt: receipt.clone(),
                    }
                } else {
                    Observation::Unknown {
                        receipt: receipt.clone(),
                    }
                });
            }
        };
        let messages = self.messages(&receipt.target, 200)?;
        let matches: Vec<_> = messages
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m.get("id").and_then(Value::as_str) == Some(message_id.as_str()))
            .collect();
        Ok(
            if matches.len() == 1
                && (matches[0].get("role").and_then(Value::as_str) == Some("user")
                    || self.policy.harness == "opencode"
                        && is_opencode_synthetic_input(
                            matches[0],
                            &receipt.target.native_session_id,
                        ))
            {
                Observation::Confirmed {
                    receipt: receipt.clone(),
                }
            } else {
                Observation::Unknown {
                    receipt: receipt.clone(),
                }
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::ahap::{AhapClient, AhapConfig};
    use crate::domain::address::NodeRef;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        time::{Duration, SystemTime, UNIX_EPOCH},
    };

    #[test]
    fn accepts_actual_codex_to_session_terminal_projection_without_synthetic_true_flag() {
        // CodexAppServerAdapter.toSession projects nativeLastTurn into meta;
        // it does not set nativeStateObserved=true on the successful path.
        let session = serde_json::json!({
            "id":"child-session",
            "harness":"codex",
            "status":"idle",
            "meta":{"nativeSessionId":"child-session","nativeLastTurn":{"turnId":"turn-7","status":"completed"}}
        });
        assert!(exact_completed_turn(
            &session,
            "child-session",
            "codex",
            "turn-7"
        ));
        assert!(!exact_completed_turn(
            &session,
            "child-session",
            "codex",
            "turn-6"
        ));
        assert!(!exact_completed_turn(
            &session,
            "child-session",
            "opencode",
            "turn-7"
        ));
    }

    #[test]
    fn refuses_unavailable_or_failed_native_turn_projection() {
        let unavailable = serde_json::json!({
            "id":"child-session","harness":"codex",
            "meta":{"nativeLastTurn":{"turnId":"turn-7","status":"completed"},"nativeTurnStateUnavailable":true}
        });
        let failed_observation = serde_json::json!({
            "id":"child-session","harness":"codex",
            "meta":{"nativeLastTurn":{"turnId":"turn-7","status":"completed"},"nativeStateObserved":false}
        });
        assert!(!exact_completed_turn(
            &unavailable,
            "child-session",
            "codex",
            "turn-7"
        ));
        assert!(!exact_completed_turn(
            &failed_observation,
            "child-session",
            "codex",
            "turn-7"
        ));
        let idle_only =
            serde_json::json!({"id":"child-session","harness":"codex","status":"idle","meta":{}});
        assert!(!exact_completed_turn(
            &idle_only,
            "child-session",
            "codex",
            "turn-7"
        ));
    }

    #[test]
    fn browser_recovery_composes_but_does_not_infer_failure_or_absence() {
        for harness in ["chatgpt", "zai"] {
            let (_fixture, adapter) =
                setup_with_policy("normal", harness, SendMode::Queue, "browser-session").unwrap();
            let target = SessionAddress {
                instance: adapter.instance.clone(),
                native_session_id: "browser-session".into(),
            };
            assert_eq!(adapter.read_boundary(&target).unwrap(), None);
            assert!(!adapter.supports_alternate(
                &target,
                &RecoveryBoundary {
                    turn_id: "turn".into(),
                    input_item_id: "input".into(),
                    cwd: "/tmp".into(),
                    provider: harness.into(),
                    model: None,
                    started_at_ms: 1,
                    failure: crate::domain::recovery::RecoveryFailure::Retryable,
                    ancestors: vec![],
                },
                &RecoveryRoute {
                    provider: "other".into(),
                    model: None
                },
            ));
            assert!(adapter.list_recent(None, 32).unwrap().sessions.is_empty());
            assert!(!adapter.confirms_absence("missing-session"));
        }
    }

    #[test]
    fn chatgpt_typed_failure_boundary_is_pinned_to_exact_latest_input() {
        let (_fixture, adapter) =
            setup_with_policy("recovery", "chatgpt", SendMode::Queue, "browser-session").unwrap();
        let target = SessionAddress {
            instance: adapter.instance.clone(),
            native_session_id: "browser-session".into(),
        };
        let boundary = adapter.read_boundary(&target).unwrap().unwrap();
        assert_eq!(boundary.turn_id, "failed-turn");
        assert_eq!(boundary.input_item_id, "latest-user");
        assert_eq!(boundary.provider, "chatgpt");
        assert_eq!(boundary.model, None);
        assert!(
            adapter
                .submit(
                    &target,
                    &boundary,
                    &RecoveryRoute {
                        provider: "chatgpt".into(),
                        model: None
                    },
                    RecoveryPermit {
                        reserve: 0,
                        quota_proof: None,
                        still_allowed: &|| true
                    },
                    "resume",
                    &RequestKey("a".repeat(64)),
                )
                .is_err()
        );
    }
    struct Temp(PathBuf);
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn setup(mode: &str) -> (Temp, AhapOpenCode) {
        setup_with_policy(mode, "opencode", SendMode::Start, "sesABC").unwrap()
    }
    fn setup_with_policy(
        mode: &str,
        harness: &str,
        initial_delivery_mode: SendMode,
        session_id: &str,
    ) -> Result<(Temp, AhapOpenCode), RegistryUnavailable> {
        let dir = std::env::temp_dir().join(format!(
            "herder-ahap-map-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&dir).unwrap();
        let script = dir.join("adapter");
        fs::write(&script,r##"#!/usr/bin/python3
import hashlib,json,os,sys,time
harness=os.environ['AHAP_HARNESS'];session=os.environ['SESSION_ID'];native_id=os.environ['NATIVE_ID']
automatic=os.environ['MODE']=='automatic'
cold=os.environ['MODE'].startswith('cold')
if automatic:native_id='msg_herderauto'+hashlib.sha256(json.dumps(['herder-opencode-synthetic-queue-v1',session,'key'],separators=(',',':')).encode()).hexdigest()
for line in sys.stdin:
 r=json.loads(line);m=r['method'];p=r.get('params',{})
 with open(os.environ['TRACE'],'a') as f:f.write(m+'\n')
 if m=='initialize':v={'harness':harness,'capabilities':{'methods':['init','sendMessage','getSession','getSessionMessages','getRecoveryBoundary']+([] if os.environ['MODE']=='no_create' else ['createSession']),'deliveryModes':['start'] if harness=='opencode' else ['queue']}}
 elif m=='init':v=None
 elif m=='createSessionWithOptions':
  with open(os.environ['TRACE']+'.create','w') as f:json.dump(p['options'],f)
  v={'id':session,'harness':harness}
 elif m=='createSession':
  with open(os.environ['TRACE']+'.create','w') as f:json.dump(p['options'],f)
  v={'id':session,'harness':harness}
 elif m=='getSession':v={'id':session,'harness':harness,'status':'idle'}
 elif m=='getRecoveryBoundary':v=({'id':session,'status':'failed','turnId':'failed-turn','inputItemId':'latest-user','startedAtMs':int(time.time()*1000)} if harness=='chatgpt' and os.environ['MODE']=='recovery' else None)
 elif m=='getQueuedContinuationState':
  mode=os.environ['MODE'];stamp=int(time.time()*1000)
  if mode=='cold_catalog_stale':stamp-=60000
  if mode=='cold_catalog_future':stamp+=60000
  v={'id':session,'harness':harness,'status':'stopped' if mode.startswith('cold_catalog_') else 'error','meta':{'nativeLoaded':mode=='cold_catalog_loaded','nativeStateObserved':mode=='cold_catalog_observed','humanStop':mode in ('cold_stopped','cold_catalog_human_stop'),'nativeColdContinuation':{'contract':'cold-queue-subscription-v1','state':'cold_preparable','sessionId':session if mode not in ('cold_invalid','cold_catalog_invalid') else 'wrong','fingerprint':'a'*64,'observedAtMs':stamp}}}
  if mode=='cold_unloaded_idle':v={'id':session,'harness':harness,'status':'idle','meta':{'nativeLoaded':False}}
  if mode=='cold_catalog_user_cancelled':v['meta']['nativeLastTurn']={'cancelledByUser':True}
  if mode=='cold_catalog_automation_stop':v['meta']['automationStop']=True
  if mode=='cold_catalog_automation_hold':v['meta']['automationStop']={'reason':'user'}
  if mode=='cold_catalog_top_human_stop':v['humanStop']=True
 elif m=='sendMessage':
  assert p['id']==session and p['options']['activeTurnOnly'] is False and p['options']['inputId']=='key'
  with open(os.environ['TRACE']+'.wire','a') as f:f.write(json.dumps(p)+'\n')
  if harness=='opencode' and not automatic:assert p['options']['start'] and p['options']['queue'] is False
  else:assert p['options']['queue'] is True and 'start' not in p['options']
  if os.environ['MODE']=='zcode_eof':sys.exit(0)
  if os.environ['MODE']=='cold_unknown':v={'ok':False,'admissionUnknown':True,'inputId':'key'}
  elif os.environ['MODE'].startswith('refused_'):
   v={'ok':False,'notSubmitted':True,'admission':'not_submitted','inputId':'key','sessionId':session,'harness':harness}
   if os.environ['MODE']=='refused_safe':v['reason']='chatgpt_baseline_draft_not_empty'
   if os.environ['MODE']=='refused_private':v['reason']='private prompt token=secret'
   if os.environ['MODE']=='refused_unknown':v.update({'reason':'chatgpt_baseline_draft_not_empty','admissionUnknown':True})
   if os.environ['MODE']=='refused_uncorrelated':v.update({'reason':'chatgpt_baseline_draft_not_empty','sessionId':'other'})
  elif os.environ['MODE']=='runner_receipt':v={'ok':True,'admitted':True,'pending':True,'inputId':'agent-herder:auto:key'}
  elif os.environ['MODE']=='missing':v={'ok':True,'admitted':True}
  else:v={'ok':True,'admitted':True,'nativeInputMessageId':native_id}
 elif m=='getSessionMessages':
  v=[{'id':native_id,'role':'user','text':'hi','inputId':'key'}]
  if os.environ['MODE']=='recovery' or os.environ['MODE']=='zcode_eof' and os.path.exists(os.environ['TRACE']+'.wire'):v=[{'id':native_id,'nativeMessageId':native_id,'role':'user','sourceCommandId':'queue_agent-herder:auto:key','sessionId':session}]
  if os.environ['MODE']=='chatgpt-turn':v=json.load(open(os.environ['TRACE']+'.messages'))
  if os.environ['MODE']=='duplicate':v.append({'id':native_id,'role':'assistant','text':'ambiguous'})
  if automatic:v=[{'id':native_id,'nativeMessageId':native_id,'role':'system','nativeInputType':'synthetic','inputId':'key','sessionId':session}]
 else:raise Exception(m)
 if m=='initialize' and os.environ['MODE']=='owner-options':v['capabilities']['methods'].append('createSessionWithOptions')
 if m=='initialize' and (automatic or os.environ['MODE']=='owner-v2'):v['capabilities'].update({'nativeProtocol':'v2','deliveryModes':['queue','start'],'nativeAutomaticContinuation':'synthetic-queue-v1'})
 if m=='initialize' and harness in ('chatgpt','zai'):v['capabilities']['nativeProtocol']='direct-cdp'
 if m=='initialize' and os.environ['MODE']=='upload-marker':v['capabilities'].update({'nativeProtocol':'direct-cdp','browserFeatures':{'attachments':True}})
 if m=='initialize' and cold:v['capabilities']['methods'].append('getQueuedContinuationState');v['capabilities']['nativeAutomaticContinuation']='cold-queue-subscription-v1'
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"##).unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
        let instance = InstanceRef {
            node: NodeRef("node".into()),
            instance_id: "profile".into(),
        };
        let client = AhapClient::open(AhapConfig {
            instance_id: "profile".into(),
            harness: harness.into(),
            executable: fs::canonicalize("/usr/bin/python3").unwrap(),
            args: vec![script.to_string_lossy().into_owned()],
            cwd: dir.clone(),
            env: vec![
                (
                    "TRACE".into(),
                    dir.join("trace").to_string_lossy().into_owned(),
                ),
                ("MODE".into(), mode.into()),
                ("SESSION_ID".into(), session_id.into()),
                (
                    "NATIVE_ID".into(),
                    if harness == "opencode" {
                        "msg_ABC"
                    } else {
                        "native/message:β"
                    }
                    .into(),
                ),
            ],
            timeout: Duration::from_secs(3),
        })
        .unwrap();
        let b = AhapOpenCode::new_with_policy(
            Arc::new(client),
            instance,
            dir.clone(),
            "fixture".into(),
            AhapPortPolicy {
                harness: harness.into(),
                initial_delivery_mode,
            },
        );
        b.map(|port| (Temp(dir), port))
    }

    #[tokio::test]
    async fn zcode_cold_queue_uses_typed_read_and_one_bounded_handoff() {
        for mode in [
            "cold",
            "cold_catalog_stopped",
            "cold_invalid",
            "cold_stopped",
            "cold_unknown",
            "cold_catalog_invalid",
            "cold_catalog_stale",
            "cold_catalog_future",
            "cold_catalog_observed",
            "cold_catalog_loaded",
            "cold_catalog_user_cancelled",
            "cold_catalog_human_stop",
            "cold_catalog_automation_stop",
            "cold_catalog_automation_hold",
            "cold_catalog_top_human_stop",
        ] {
            let (fixture, adapter) =
                setup_with_policy(mode, "zcode", SendMode::Queue, "cold-exact").unwrap();
            assert!(adapter.automatic_continuation_supported());
            let address = SessionAddress {
                instance: adapter.instance.clone(),
                native_session_id: "cold-exact".into(),
            };
            let snapshot = adapter.snapshot(&address).await.unwrap();
            let invalid = matches!(
                mode,
                "cold_invalid"
                    | "cold_catalog_invalid"
                    | "cold_catalog_stale"
                    | "cold_catalog_future"
                    | "cold_catalog_observed"
                    | "cold_catalog_loaded"
            );
            let stopped = mode == "cold_stopped"
                || (mode.starts_with("cold_catalog_") && mode != "cold_catalog_stopped");
            assert_eq!(snapshot.human_stop, stopped, "{mode}");
            if invalid {
                assert_eq!(snapshot.activity, SessionActivity::Unknown);
            } else {
                assert_eq!(snapshot.activity, SessionActivity::ColdPreparable);
            }
            let plan = crate::domain::adapter::decide_send(
                &snapshot,
                &crate::domain::adapter::SendCommand {
                    mode: SendMode::Queue,
                },
            );
            if invalid || stopped {
                assert!(plan.is_err());
            } else {
                let outcome =
                    adapter.submit_bounded(plan.unwrap(), "hi", &RequestKey("key".into()));
                if mode == "cold_unknown" {
                    assert!(matches!(outcome, Err(SubmitError::OutcomeUnknown { .. })));
                } else {
                    assert!(outcome.is_ok());
                }
            }
            let trace = fs::read_to_string(fixture.0.join("trace")).unwrap();
            assert!(
                trace
                    .lines()
                    .any(|line| line == "getQueuedContinuationState")
            );
            assert!(!trace.lines().any(|line| line == "getSession"));
            assert_eq!(
                trace.lines().filter(|line| *line == "sendMessage").count(),
                usize::from(!invalid && !stopped)
            );
        }
    }

    #[tokio::test]
    async fn automatic_composition_sets_typed_origin_and_confirms_exact_synthetic_receipt() {
        for automatic in [false, true] {
            let (fixture, adapter) =
                setup_with_policy("automatic", "opencode", SendMode::Queue, "ses_ABC").unwrap();
            assert!(adapter.automatic_continuation_supported());
            let control = if automatic {
                adapter.for_automatic_continuation()
            } else {
                adapter.clone()
            };
            let address = SessionAddress {
                instance: adapter.instance.clone(),
                native_session_id: "ses_ABC".into(),
            };
            let snapshot = adapter.snapshot(&address).await.unwrap();
            let plan = crate::domain::adapter::decide_send(
                &snapshot,
                &crate::domain::adapter::SendCommand {
                    mode: SendMode::Queue,
                },
            )
            .unwrap();
            let admission = control
                .submit_bounded(plan, "hi", &RequestKey("key".into()))
                .unwrap();
            assert!(matches!(
                adapter.reconcile(&admission.receipt).await.unwrap(),
                Observation::Confirmed { .. }
            ));
            let wire = fs::read_to_string(fixture.0.join("trace.wire")).unwrap();
            let rows: Vec<Value> = wire
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[0].pointer("/options/origin").and_then(Value::as_str),
                automatic.then_some("automation")
            );
            assert_eq!(rows[0].pointer("/options/queue"), Some(&json!(true)));
        }
    }

    #[test]
    fn attachments_marker_on_a_non_browser_harness_cannot_enable_uploads() {
        use crate::domain::attachment::InlineAttachment;
        let (fixture, adapter) = setup("upload-marker");
        assert!(!adapter.supports_attachments());
        let files = [InlineAttachment {
            name: "x".into(),
            mime_type: "text/plain".into(),
            data_base64: "eA==".into(),
        }];
        let payload = SendPayload::new("caption", &files).unwrap();
        let plan = DispatchPlan {
            target: SessionAddress {
                instance: adapter.instance.clone(),
                native_session_id: "sesABC".into(),
            },
            mode: SendMode::Start,
            expected_turn: None,
        };
        assert!(matches!(
            adapter.submit_bounded_payload(plan, payload, &RequestKey("key".into())),
            Err(SubmitError::DefinitelyNotSent { .. })
        ));
        assert!(
            !fs::read_to_string(fixture.0.join("trace"))
                .unwrap()
                .lines()
                .any(|m| m == "sendMessage")
        );
    }

    #[test]
    fn automatic_clone_refuses_without_the_explicit_native_capability() {
        let (fixture, adapter) = setup("success");
        let plan = DispatchPlan {
            target: SessionAddress {
                instance: adapter.instance.clone(),
                native_session_id: "sesABC".into(),
            },
            mode: SendMode::Queue,
            expected_turn: None,
        };
        assert!(matches!(
            adapter.for_automatic_continuation().submit_bounded(
                plan,
                "hi",
                &RequestKey("key".into())
            ),
            Err(SubmitError::DefinitelyNotSent { .. })
        ));
        assert!(
            !fs::read_to_string(fixture.0.join("trace"))
                .unwrap()
                .lines()
                .any(|line| line == "sendMessage")
        );
    }

    #[test]
    fn remote_codex_create_options_reach_only_a_capable_executor() {
        let options = crate::application::scoped_stop::CodexCreateOptions {
            name: None,
            model: Some("gpt-6.2-sol".into()),
            cwd: Some("/target/project".into()),
            reasoning_effort: Some("low".into()),
            service_tier: Some("normal".into()),
        };
        let (old, legacy) =
            setup_with_policy("success", "codex", SendMode::Queue, "thread").unwrap();
        assert!(matches!(
            legacy.create_root_with_options("key", "", &options),
            Err(SubmitError::DefinitelyNotSent { .. })
        ));
        assert!(
            !fs::read_to_string(old.0.join("trace"))
                .unwrap()
                .contains("createSession")
        );

        let (current, adapter) =
            setup_with_policy("owner-options", "codex", SendMode::Queue, "thread").unwrap();
        let address = adapter
            .create_root_with_options("key", "", &options)
            .unwrap();
        assert_eq!(address.native_session_id, "thread");
        let wire: Value =
            serde_json::from_slice(&fs::read(current.0.join("trace.create")).unwrap()).unwrap();
        assert_eq!(
            wire,
            json!({"name":"fixture","cwd":"/target/project","model":"gpt-6.2-sol","reasoningEffort":"low","serviceTier":"normal"})
        );
    }

    #[test]
    fn opencode_model_and_cwd_use_create_session() {
        let options = crate::application::scoped_stop::CodexCreateOptions {
            model: Some("opencodex/gpt-5.6-sol".into()),
            cwd: Some("/target/project".into()),
            ..Default::default()
        };
        let (v22_fixture, v22) = setup("success");
        assert!(matches!(
            v22.create_root_with_options("key", "", &options),
            Err(SubmitError::DefinitelyNotSent { .. })
        ));
        assert!(
            !fs::read_to_string(v22_fixture.0.join("trace"))
                .unwrap()
                .lines()
                .any(|line| line == "createSession")
        );

        let (fixture, adapter) = setup("owner-v2");
        adapter
            .create_root_with_options("key", "", &options)
            .unwrap();
        let wire: Value =
            serde_json::from_slice(&fs::read(fixture.0.join("trace.create")).unwrap()).unwrap();
        assert_eq!(
            wire,
            json!({"name":"fixture","cwd":"/target/project","model":"opencodex/gpt-5.6-sol"})
        );
        assert!(
            fs::read_to_string(fixture.0.join("trace"))
                .unwrap()
                .lines()
                .any(|line| line == "createSession")
        );
        let creates_before_invalid = fs::read_to_string(fixture.0.join("trace"))
            .unwrap()
            .lines()
            .filter(|line| *line == "createSession")
            .count();
        for model in ["gpt-5", "/gpt-5", "opencodex/"] {
            let mut invalid = options.clone();
            invalid.model = Some(model.into());
            assert!(matches!(
                adapter.create_root_with_options("invalid", "", &invalid),
                Err(SubmitError::DefinitelyNotSent { .. })
            ));
        }
        assert_eq!(
            fs::read_to_string(fixture.0.join("trace"))
                .unwrap()
                .lines()
                .filter(|line| *line == "createSession")
                .count(),
            creates_before_invalid
        );
        let mut nested = options;
        nested.model = Some("opencodex/gpt-5/preview".into());
        adapter
            .create_root_with_options("nested", "", &nested)
            .unwrap();
    }
    #[tokio::test]
    async fn existing_session_send_does_not_require_create_capability() {
        let (f, b) = setup("no_create");
        let a = SessionAddress {
            instance: b.instance.clone(),
            native_session_id: "sesABC".into(),
        };
        assert!(b.create_root_bounded("create", "prompt").is_err());
        let snapshot = b.snapshot(&a).await.unwrap();
        let plan = crate::domain::adapter::decide_send(
            &snapshot,
            &crate::domain::adapter::SendCommand {
                mode: SendMode::Start,
            },
        )
        .unwrap();
        let receipt = b
            .submit_bounded(plan, "hi", &RequestKey("key".into()))
            .unwrap();
        assert!(matches!(
            b.reconcile(&receipt.receipt).await.unwrap(),
            Observation::Confirmed { .. }
        ));
        drop(b);
        let trace = fs::read_to_string(f.0.join("trace")).unwrap();
        assert!(!trace.lines().any(|m| m == "createSession"));
    }
    #[test]
    fn chatgpt_completion_message_receipt_decoder_preserves_kind_and_native_id() {
        assert_eq!(
            native_message_id_from_receipt("legacy-input").unwrap(),
            "legacy-input"
        );
        for id in ["current-input", "ahap-receipt:v1:literal-native-id"] {
            let receipt = ReceiptReference::Message(id.into()).encode();
            assert_eq!(native_message_id_from_receipt(&receipt).unwrap(), id);
            assert_eq!(completion_event_id_from_receipt(&receipt).unwrap(), id);
        }
        let turn = ReceiptReference::Turn("native-turn".into()).encode();
        assert!(native_message_id_from_receipt(&turn).is_err());
        assert_eq!(
            completion_event_id_from_receipt(&turn).unwrap(),
            "native-turn"
        );
        for invalid in [
            "",
            "ahap-receipt:v1:not-json",
            "ahap-receipt:v1:{\"kind\":\"other\",\"native_id\":\"input\"}",
        ] {
            assert!(native_message_id_from_receipt(invalid).is_err());
            assert!(completion_event_id_from_receipt(invalid).is_err());
        }
    }

    #[test]
    fn chatgpt_completion_reads_exact_final_answer_for_latest_native_input() {
        use crate::application::scoped_stop::wait_automation::{
            NativeTurnReader, NativeTurnStatus,
        };
        let (f, adapter) =
            setup_with_policy("chatgpt-turn", "chatgpt", SendMode::Queue, "chatgpt::child")
                .unwrap();
        let target = SessionAddress {
            instance: adapter.instance.clone(),
            native_session_id: "chatgpt::child".into(),
        };
        let row = |id, role, text| {
            json!({
                "id":id, "nativeMessageId":id, "sessionId":"chatgpt::child", "role":role, "text":text
            })
        };
        let final_answer = |id, text| {
            let mut answer = row(id, "assistant", text);
            answer["phase"] = json!("final");
            answer["completionStatus"] = json!("finished_successfully");
            answer["endTurn"] = json!(true);
            answer
        };
        let mut commentary = row("commentary", "assistant", "not the final answer");
        commentary["phase"] = json!("commentary");
        commentary["endTurn"] = json!(false);
        let complete = vec![
            row("old-input", "user", "old question"),
            final_answer("old-answer", "stale answer"),
            row("current-input", "user", "current question"),
            commentary,
            final_answer("current-answer", "PONG callback"),
        ];
        let write = |rows: &[Value]| {
            fs::write(
                f.0.join("trace.messages"),
                serde_json::to_vec(rows).unwrap(),
            )
            .unwrap()
        };
        write(&complete);
        let observed = adapter
            .current_turn(&target)
            .unwrap()
            .expect("terminal ChatGPT turn");
        assert_eq!(observed.turn_id, "current-input");
        assert_eq!(observed.status, NativeTurnStatus::Completed);
        assert_eq!(observed.last_assistant.as_deref(), Some("PONG callback"));
        assert_eq!(
            adapter.observed_turn(&target, "current-input").unwrap(),
            Some(observed)
        );
        assert!(
            adapter
                .observed_turn(&target, "old-input")
                .unwrap()
                .is_none()
        );
        assert!(
            adapter
                .confirms_completed_turn(&target, "current-input")
                .unwrap()
        );
        assert!(
            !adapter
                .confirms_completed_turn(&target, "old-input")
                .unwrap()
        );

        for (field, value) in [
            ("endTurn", json!(false)),
            ("completionStatus", json!("in_progress")),
        ] {
            let mut rows = complete.clone();
            rows[4][field] = value;
            write(&rows);
            let turn = adapter
                .current_turn(&target)
                .unwrap()
                .expect("running native input");
            assert_eq!(turn.status, NativeTurnStatus::Running, "{field}");
            assert_eq!(turn.last_assistant, None);
            assert!(
                !adapter
                    .confirms_completed_turn(&target, "current-input")
                    .unwrap()
            );
        }
        for (field, value) in [
            ("endTurn", Value::Null),
            ("completionStatus", Value::Null),
            ("phase", json!("commentary")),
            ("phase", json!("analysis")),
            ("recipient", json!("private-tool")),
            ("role", json!("tool")),
            ("sessionId", json!("chatgpt::other")),
            ("nativeMessageId", json!("other-answer")),
            ("id", json!("current-input")),
            ("partial", json!(true)),
        ] {
            let mut rows = complete.clone();
            rows[4][field] = value;
            write(&rows);
            assert!(adapter.current_turn(&target).unwrap().is_none(), "{field}");
        }
        write(&complete[..3]);
        assert!(adapter.current_turn(&target).unwrap().is_none());
        let mut newer = complete;
        newer.push(row("later-input", "user", "unrelated later turn"));
        write(&newer);
        assert!(
            adapter
                .observed_turn(&target, "current-input")
                .unwrap()
                .is_none()
        );
        assert!(
            !adapter
                .confirms_completed_turn(&target, "current-input")
                .unwrap()
        );
        drop(adapter);
        assert!(
            !fs::read_to_string(f.0.join("trace"))
                .unwrap()
                .lines()
                .any(|method| matches!(method, "sendMessage" | "createSession"))
        );
    }

    #[test]
    fn browser_adapter_refusal_preserves_only_closed_reasons_and_unknown_stays_unknown() {
        for (mode, expected) in [
            ("refused_safe", Some("chatgpt_baseline_draft_not_empty")),
            ("refused_private", Some("native_adapter_refused")),
            ("refused_missing", Some("native_adapter_refused")),
            ("refused_unknown", None),
            ("refused_uncorrelated", None),
        ] {
            let (f, b) = setup_with_policy(mode, "chatgpt", SendMode::Queue, "chat").unwrap();
            let target = SessionAddress {
                instance: b.instance.clone(),
                native_session_id: "chat".into(),
            };
            let result = b.send_message(
                target,
                json!({"activeTurnOnly":false,"inputId":"key","queue":true}),
                &RequestKey("key".into()),
                None,
            );
            match (expected, result) {
                (Some(expected), Err(SubmitError::DefinitelyNotSent { reason })) => {
                    assert_eq!(reason, expected, "{mode}");
                }
                (None, Err(SubmitError::OutcomeUnknown { .. })) => {}
                (expected, result) => panic!("{mode}: expected {expected:?}, got {result:?}"),
            }
            drop(b);
            let trace = fs::read_to_string(f.0.join("trace")).unwrap();
            assert_eq!(
                trace.lines().filter(|m| *m == "sendMessage").count(),
                1,
                "{mode}"
            );
        }
    }

    #[tokio::test]
    async fn exact_start_receipt_and_native_readback() {
        let (f, b) = setup("success");
        let a = b.create_root_bounded("create", "prompt").unwrap();
        assert_eq!(b.initial_delivery_mode(), SendMode::Start);
        let snapshot = b.snapshot(&a).await.unwrap();
        assert_eq!(snapshot.activity, SessionActivity::Idle);
        let plan = crate::domain::adapter::decide_send(
            &snapshot,
            &crate::domain::adapter::SendCommand {
                mode: SendMode::Start,
            },
        )
        .unwrap();
        let admission = b
            .submit_bounded(plan, "hi", &RequestKey("key".into()))
            .unwrap();
        assert!(matches!(
            b.reconcile(&admission.receipt).await.unwrap(),
            Observation::Confirmed { .. }
        ));
        let mut other = admission.receipt.clone();
        other.native_id = "msg_other".into();
        assert!(matches!(
            b.reconcile(&other).await.unwrap(),
            Observation::Unknown { .. }
        ));
        drop(b);
        assert_eq!(
            fs::read_to_string(f.0.join("trace"))
                .unwrap()
                .lines()
                .filter(|x| *x == "sendMessage")
                .count(),
            1
        );
    }
    #[tokio::test]
    async fn missing_native_receipt_stays_unknown_and_wrong_instance_does_not_send() {
        let (f, b) = setup("missing");
        let mut a = b.create_root_bounded("create", "prompt").unwrap();
        a.instance.node.0 = "other".into();
        let wrong = DispatchPlan {
            target: a.clone(),
            mode: SendMode::Start,
            expected_turn: None,
        };
        assert!(matches!(
            b.submit_bounded(wrong, "hi", &RequestKey("key".into())),
            Err(SubmitError::DefinitelyNotSent { .. })
        ));
        a.instance = b.instance.clone();
        let p = DispatchPlan {
            target: a,
            mode: SendMode::Start,
            expected_turn: None,
        };
        assert!(matches!(
            b.submit_bounded(p, "hi", &RequestKey("key".into())),
            Err(SubmitError::OutcomeUnknown { .. })
        ));
        drop(b);
        assert_eq!(
            fs::read_to_string(f.0.join("trace"))
                .unwrap()
                .lines()
                .filter(|x| *x == "sendMessage")
                .count(),
            1
        );
    }
    #[tokio::test]
    async fn duplicate_native_id_across_roles_is_unknown() {
        let (_f, b) = setup("duplicate");
        let a = b.create_root_bounded("create", "prompt").unwrap();
        let receipt = NativeReceipt {
            target: a,
            native_id: "msg_ABC".into(),
        };
        assert!(matches!(
            b.reconcile(&receipt).await.unwrap(),
            Observation::Unknown { .. }
        ));
    }

    #[tokio::test]
    async fn zcode_queue_uses_opaque_ids_and_runner_receipt_stays_unknown_once() {
        let (f, b) = setup_with_policy(
            "runner_receipt",
            "zcode",
            SendMode::Queue,
            "session:opaque/β",
        )
        .unwrap();
        assert_eq!(b.client.harness(), "zcode");
        assert_eq!(b.initial_delivery_mode(), SendMode::Queue);

        let address = b.create_root_bounded("create", "prompt").unwrap();
        assert_eq!(address.native_session_id, "session:opaque/β");
        let snapshot = b.snapshot(&address).await.unwrap();
        assert_eq!(snapshot.capabilities[1].name, "deliver.queue");
        assert_eq!(snapshot.capabilities[1].supported, Support::Supported);
        let mut wrong_mode = crate::domain::adapter::decide_send(
            &snapshot,
            &crate::domain::adapter::SendCommand {
                mode: SendMode::Queue,
            },
        )
        .unwrap();
        wrong_mode.mode = SendMode::Start;
        assert!(matches!(
            b.submit_bounded(wrong_mode, "hi", &RequestKey("key".into())),
            Err(SubmitError::DefinitelyNotSent { .. })
        ));

        let plan = crate::domain::adapter::decide_send(
            &snapshot,
            &crate::domain::adapter::SendCommand {
                mode: SendMode::Queue,
            },
        )
        .unwrap();
        assert!(matches!(
            b.submit_bounded(plan, "hi", &RequestKey("key".into())),
            Err(SubmitError::OutcomeUnknown { .. })
        ));

        let readback = NativeReceipt {
            target: address,
            native_id: "native/message:β".into(),
        };
        assert!(matches!(
            b.reconcile(&readback).await.unwrap(),
            Observation::Confirmed { .. }
        ));
        drop(b);
        let trace = fs::read_to_string(f.0.join("trace")).unwrap();
        assert_eq!(trace.lines().filter(|m| *m == "sendMessage").count(), 1);
    }

    #[test]
    fn configured_harness_and_instance_must_match_verified_client() {
        let (f, b) =
            setup_with_policy("success", "zcode", SendMode::Queue, "session:opaque").unwrap();
        let opencode_policy = AhapPortPolicy {
            harness: "opencode".into(),
            initial_delivery_mode: SendMode::Start,
        };
        assert!(
            AhapOpenCode::new_with_policy(
                b.client.clone(),
                b.instance.clone(),
                b.cwd.clone(),
                b.name.clone(),
                opencode_policy,
            )
            .is_err()
        );
        let mut other_instance = b.instance.clone();
        other_instance.instance_id = "other-profile".into();
        assert!(
            AhapOpenCode::new_with_policy(
                b.client.clone(),
                other_instance,
                b.cwd.clone(),
                b.name.clone(),
                b.policy.clone(),
            )
            .is_err()
        );
        drop(b);
        assert_eq!(
            fs::read_to_string(f.0.join("trace"))
                .unwrap()
                .lines()
                .count(),
            2
        );
    }

    #[test]
    fn native_ids_are_opaque_bounded_and_control_free() {
        assert!(valid_native_id("session:opaque/β"));
        assert!(valid_native_id("native/message:β"));
        assert!(!valid_native_id(""));
        assert!(!valid_native_id(&"x".repeat(4097)));
        assert!(!valid_native_id("session\nforged"));
    }

    #[test]
    fn recovery_requires_one_native_user_message_with_exact_session_and_key_evidence() {
        let row = json!({"id":"msg-native","nativeMessageId":"msg-native","role":"user",
            "sessionId":"session-a","sourceCommandId":"queue_agent-herder:auto:request-k"});
        let messages = json!([row.clone()]);
        assert_eq!(
            recovered_message_id(&messages, "session-a", "request-k", "zcode"),
            Some("msg-native".into())
        );
        assert_eq!(
            recovered_message_id(&messages, "session-b", "request-k", "zcode"),
            None
        );
        assert_eq!(
            recovered_message_id(&messages, "session-a", "other-key", "zcode"),
            None
        );
        assert_eq!(
            recovered_message_id(&messages, "session-a", "request-k", "opencode"),
            None
        );
        let opencode = json!([{"id":"msg-opencode","nativeMessageId":"msg-opencode","role":"user",
            "sessionId":"session-a","inputId":"request-k"}]);
        assert_eq!(
            recovered_message_id(&opencode, "session-a", "request-k", "opencode"),
            Some("msg-opencode".into())
        );
        assert_eq!(
            recovered_message_id(&opencode, "session-a", "other-key", "opencode"),
            None
        );
        assert_eq!(
            recovered_message_id(
                &json!([row.clone(), row.clone()]),
                "session-a",
                "request-k",
                "zcode"
            ),
            None
        );
        for field in ["nativeMessageId", "sourceCommandId"] {
            let mut incomplete = row.clone();
            incomplete.as_object_mut().unwrap().remove(field);
            assert_eq!(
                recovered_message_id(&json!([incomplete]), "session-a", "request-k", "zcode"),
                None
            );
        }
        let mut conflicting = row.clone();
        conflicting["inputId"] = json!("different-key");
        assert_eq!(
            recovered_message_id(&json!([conflicting]), "session-a", "request-k", "zcode"),
            None
        );
        let mut synthetic = row.clone();
        synthetic["id"] = json!("zcode-message-0");
        assert_eq!(
            recovered_message_id(&json!([synthetic]), "session-a", "request-k", "zcode"),
            None
        );
        let mut assistant = row;
        assistant["role"] = json!("assistant");
        assert_eq!(
            recovered_message_id(&json!([assistant]), "session-a", "request-k", "zcode"),
            None
        );
    }

    #[test]
    fn zcode_recovery_requires_automation_anchor_and_rejects_reserved_key_aliases() {
        let base = json!({"id":"msg-native","nativeMessageId":"msg-native","role":"user"});
        for fields in [
            json!({"sourceCommandId":"request-k"}),
            json!({"inputId":"request-k"}),
            json!({"inputId":"agent-herder:auto:request-k"}),
            json!({"sourceCommandId":"request-k","inputId":"request-k"}),
        ] {
            let mut row = base.clone();
            row.as_object_mut()
                .unwrap()
                .extend(fields.as_object().unwrap().clone());
            assert_eq!(
                recovered_message_id(&json!([row]), "session-a", "request-k", "zcode"),
                None
            );
        }
        for anchor in [
            "agent-herder:auto:request-k",
            "queue_agent-herder:auto:request-k",
        ] {
            let mut row = base.clone();
            row["sourceCommandId"] = json!(anchor);
            row["inputId"] = json!("request-k");
            assert_eq!(
                recovered_message_id(&json!([row.clone()]), "session-a", "request-k", "zcode"),
                Some("msg-native".into())
            );
            row["sessionId"] = json!("other-session");
            assert_eq!(
                recovered_message_id(&json!([row]), "session-a", "request-k", "zcode"),
                None
            );
        }
        for key in [
            "agent-herder:auto:request-k",
            "queue_agent-herder:auto:request-k",
        ] {
            let mut row = base.clone();
            row["sourceCommandId"] = json!(key);
            assert_eq!(
                recovered_message_id(&json!([row]), "session-a", key, "zcode"),
                None
            );
        }
        let key = "create-prompt:782a4a3d9263b0e2690f1847a710fd7597a48c57a9e0f04e8cf5a24dc85b672d";
        let row = json!({"id":"msg_mwfieii0_d643363f-cb40-4f1d-a28f-570d5ee3a54c",
            "nativeMessageId":"msg_mwfieii0_d643363f-cb40-4f1d-a28f-570d5ee3a54c","role":"user",
            "sessionId":"sess_bae78beb-46f1-4199-8eaa-d1a145b1833e",
            "sourceCommandId":format!("agent-herder:auto:{key}")});
        assert_eq!(
            recovered_message_id(
                &json!([row]),
                "sess_bae78beb-46f1-4199-8eaa-d1a145b1833e",
                key,
                "zcode"
            ),
            Some("msg_mwfieii0_d643363f-cb40-4f1d-a28f-570d5ee3a54c".into())
        );
    }

    #[tokio::test]
    async fn zcode_unloaded_idle_requires_cold_proof() {
        let (_fixture, port) =
            setup_with_policy("cold_unloaded_idle", "zcode", SendMode::Queue, "cold").unwrap();
        let address = SessionAddress {
            instance: port.instance.clone(),
            native_session_id: "cold".into(),
        };
        assert_eq!(
            port.snapshot(&address).await.unwrap().activity,
            SessionActivity::Unknown
        );
    }

    #[tokio::test]
    async fn zcode_recovers_original_queue_after_runner_eof() {
        let (fixture, port) =
            setup_with_policy("zcode_eof", "zcode", SendMode::Queue, "existing").unwrap();
        let address = SessionAddress {
            instance: port.instance.clone(),
            native_session_id: "existing".into(),
        };
        let key = RequestKey("key".into());
        let plan = DispatchPlan {
            target: address.clone(),
            mode: SendMode::Queue,
            expected_turn: None,
        };
        assert!(matches!(
            port.submit_bounded(plan, "hi", &key),
            Err(SubmitError::OutcomeUnknown { .. })
        ));
        let receipt = port
            .recover_admission(&address, &key)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            port.reconcile(&receipt).await.unwrap(),
            Observation::Confirmed { .. }
        ));
        let trace = fs::read_to_string(fixture.0.join("trace")).unwrap();
        assert_eq!(
            trace
                .lines()
                .filter(|method| *method == "sendMessage")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn zcode_lost_ack_recovery_uses_only_bounded_native_reads() {
        let (fixture, adapter) =
            setup_with_policy("recovery", "zcode", SendMode::Queue, "session:opaque").unwrap();
        let target = SessionAddress {
            instance: adapter.instance.clone(),
            native_session_id: "session:opaque".into(),
        };
        let receipt = adapter
            .recover_admission(&target, &RequestKey("key".into()))
            .await
            .unwrap()
            .unwrap();
        assert!(
            matches!(ReceiptReference::decode(&receipt.native_id).unwrap(), ReceiptReference::Message(id) if id == "native/message:β")
        );
        assert!(matches!(
            adapter.reconcile(&receipt).await.unwrap(),
            Observation::Confirmed { .. }
        ));
        drop(adapter);
        let trace = fs::read_to_string(fixture.0.join("trace")).unwrap();
        assert!(trace.lines().all(|method| matches!(
            method,
            "initialize" | "init" | "getSession" | "getSessionMessages"
        )));
        assert_eq!(
            trace
                .lines()
                .filter(|method| *method == "getSessionMessages")
                .count(),
            2
        );
    }
}

fn automatic_continuation_supported(harness: &str, capabilities: &Value) -> bool {
    let admission = capabilities
        .get("nativeAutomaticContinuation")
        .and_then(Value::as_str);
    if harness == "opencode" {
        capabilities.get("nativeProtocol").and_then(Value::as_str) == Some("v2")
            && admission == Some("synthetic-queue-v1")
            && capabilities
                .get("deliveryModes")
                .and_then(Value::as_array)
                .is_some_and(|modes| modes.iter().any(|mode| mode.as_str() == Some("queue")))
    } else if harness == "zcode" {
        admission == Some("cold-queue-subscription-v1")
            && capabilities
                .get("deliveryModes")
                .and_then(Value::as_array)
                .is_some_and(|modes| modes.iter().any(|mode| mode.as_str() == Some("queue")))
            && capabilities
                .get("methods")
                .and_then(Value::as_array)
                .is_some_and(|methods| {
                    methods
                        .iter()
                        .any(|method| method.as_str() == Some("getQueuedContinuationState"))
                })
    } else {
        admission != Some("unsupported-no-idle-admission-v1")
    }
}

fn zcode_cold_preparable(value: &Value, session_id: &str) -> bool {
    value.pointer("/meta/nativeLoaded").and_then(Value::as_bool) == Some(false)
        && value
            .pointer("/meta/nativeStateObserved")
            .and_then(Value::as_bool)
            == Some(false)
        && value
            .pointer("/meta/nativeColdContinuation/contract")
            .and_then(Value::as_str)
            == Some("cold-queue-subscription-v1")
        && value
            .pointer("/meta/nativeColdContinuation/state")
            .and_then(Value::as_str)
            == Some("cold_preparable")
        && value
            .pointer("/meta/nativeColdContinuation/sessionId")
            .and_then(Value::as_str)
            == Some(session_id)
        && value
            .pointer("/meta/nativeColdContinuation/fingerprint")
            .and_then(Value::as_str)
            .is_some_and(|hash| {
                hash.len() == 64
                    && hash
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
        && value
            .pointer("/meta/nativeColdContinuation/observedAtMs")
            .and_then(Value::as_u64)
            .is_some_and(|observed| {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .is_some_and(|now| {
                        observed > 0
                            && u128::from(observed) <= now.as_millis()
                            && now.as_millis() - u128::from(observed) <= 10_000
                    })
            })
}

#[cfg(test)]
#[path = "../../../../tests/ahap_v1_reuse.rs"]
mod ahap_v1_reuse;

#[cfg(test)]
mod canonical_wait_turn_tests {
    use super::*;
    use crate::application::scoped_stop::wait_automation::NativeTurnStatus;

    #[test]
    fn zcode_cold_preparation_requires_exact_marker_and_bound_native_proof() {
        let capabilities = json!({"deliveryModes":["queue"],"methods":["getQueuedContinuationState"],
            "nativeAutomaticContinuation":"cold-queue-subscription-v1"});
        assert!(automatic_continuation_supported("zcode", &capabilities));
        for missing in ["deliveryModes", "methods", "nativeAutomaticContinuation"] {
            let mut value = capabilities.clone();
            value.as_object_mut().unwrap().remove(missing);
            assert!(!automatic_continuation_supported("zcode", &value));
        }
        let observed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let exact = json!({"status":"error","meta":{"nativeLoaded":false,"nativeStateObserved":false,
            "nativeColdContinuation":{"contract":"cold-queue-subscription-v1","state":"cold_preparable",
                "sessionId":"native-exact","fingerprint":"a".repeat(64),"observedAtMs":observed}}});
        assert!(zcode_cold_preparable(&exact, "native-exact"));
        assert!(!zcode_cold_preparable(&exact, "native-other"));
        for (field, replacement) in [
            ("contract", json!("unknown")),
            ("state", json!("idle")),
            ("fingerprint", json!("g".repeat(64))),
            ("fingerprint", json!("a")),
            ("observedAtMs", json!(0)),
            ("observedAtMs", json!(-1)),
        ] {
            let mut value = exact.clone();
            value["meta"]["nativeColdContinuation"][field] = replacement;
            assert!(!zcode_cold_preparable(&value, "native-exact"));
        }
        for field in ["nativeLoaded", "nativeStateObserved"] {
            let mut value = exact.clone();
            value["meta"][field] = json!(true);
            assert!(!zcode_cold_preparable(&value, "native-exact"));
        }
    }

    #[test]
    fn opencode_queue_and_absent_marker_never_prove_automatic_continuation() {
        for capabilities in [
            json!({}),
            json!({"nativeProtocol":"v2","deliveryModes":["queue","steer","start"]}),
            json!({"nativeProtocol":"v22","deliveryModes":["start"]}),
            json!({"nativeProtocol":"v2","nativeAutomaticContinuation":"unsupported-no-idle-admission-v1"}),
        ] {
            assert!(!automatic_continuation_supported("opencode", &capabilities));
        }
        assert!(automatic_continuation_supported(
            "opencode",
            &json!({
                "nativeProtocol":"v2", "deliveryModes":["queue"],
                "nativeAutomaticContinuation":"synthetic-queue-v1"
            })
        ));
        for unsupported in [
            json!({"nativeProtocol":"v22","deliveryModes":["queue"],"nativeAutomaticContinuation":"synthetic-queue-v1"}),
            json!({"nativeProtocol":"v2","deliveryModes":["start"],"nativeAutomaticContinuation":"synthetic-queue-v1"}),
            json!({"deliveryModes":["queue"],"nativeAutomaticContinuation":"synthetic-queue-v1"}),
        ] {
            assert!(!automatic_continuation_supported("opencode", &unsupported));
        }
        assert!(automatic_continuation_supported("codex", &json!({})));
        assert!(!automatic_continuation_supported(
            "codex",
            &json!({"nativeAutomaticContinuation":"unsupported-no-idle-admission-v1"})
        ));
    }
    #[test]
    fn synthetic_receipt_requires_exact_native_type_session_key_and_digest() {
        let key = "process-wake:exact-key";
        let session = "ses_exact";
        let binding =
            serde_json::to_vec(&("herder-opencode-synthetic-queue-v1", session, key)).unwrap();
        let id = format!(
            "msg_herderauto{}",
            Sha256::digest(binding)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        let row = json!({"id":id,"nativeMessageId":id,"role":"system",
            "nativeInputType":"synthetic","inputId":key,"sessionId":session});
        assert!(is_opencode_synthetic_input(&row, session));
        assert_eq!(
            recovered_message_id(&json!([row.clone()]), session, key, "opencode"),
            Some(id)
        );
        assert_eq!(
            recovered_message_id(&json!([row.clone()]), session, key, "codex"),
            None
        );
        for (field, value) in [
            ("nativeInputType", json!("other")),
            ("id", json!("msg_other")),
            ("nativeMessageId", json!("msg_other")),
            ("inputId", json!("different-key")),
            ("sessionId", json!("ses_other")),
            ("role", json!("assistant")),
        ] {
            let mut invalid = row.clone();
            invalid[field] = value;
            assert!(!is_opencode_synthetic_input(&invalid, session));
            assert_eq!(
                recovered_message_id(&json!([invalid]), session, key, "opencode"),
                None
            );
        }
    }

    #[test]
    fn native_turn_requires_exact_identity_and_explicit_status() {
        let base = json!({"id":"child","harness":"codex","status":"idle",
            "meta":{"nativeLastTurn":{"turnId":"turn-1","status":"failed"}}});
        assert_eq!(
            exact_native_turn(&base, "child", "codex").unwrap().status,
            NativeTurnStatus::Failed
        );
        assert!(exact_native_turn(&base, "other", "codex").is_none());
        assert!(exact_native_turn(&base, "child", "other").is_none());
        for (path, value) in [
            ("nativeStateObserved", json!(false)),
            ("nativeTurnStateUnavailable", json!(true)),
            ("nativeSessionId", json!("other")),
        ] {
            let mut rejected = base.clone();
            rejected["meta"][path] = value;
            assert!(exact_native_turn(&rejected, "child", "codex").is_none());
        }
        let idle = json!({"id":"child","harness":"codex","status":"idle"});
        assert!(exact_native_turn(&idle, "child", "codex").is_none());
        let mut ambiguous = base;
        ambiguous["nativeLastTurn"] = json!({"turnId":"another","status":"completed"});
        assert!(exact_native_turn(&ambiguous, "child", "codex").is_none());
    }
}
