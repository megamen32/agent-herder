use super::*;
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
                last_work_at_ms: Some(timestamp),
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

#[cfg(any(target_os = "linux", target_os = "macos"))]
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
    /// The executable of the runner behind this adapter now; it changes on a runner swap.
    pub fn runner_executable(&self) -> std::path::PathBuf {
        self.client.runner_executable()
    }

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

    pub fn capabilities(&self) -> std::sync::Arc<Value> {
        self.client.capabilities()
    }

    pub(super) fn native_browser(&self) -> bool {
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

    pub fn owner_read(&self, method: &str, params: Value) -> Result<Value, AhapError> {
        self.client.call(method, params)
    }

    pub fn owner_bounded_listing(&self, params: Value) -> Result<Value, AhapError> {
        self.client.call_bounded_listing(params)
    }

    pub fn raw_call(&self, method: &str, params: Value) -> Result<Value, ReadError> {
        self.owner_read(method, params).map_err(|err| match err {
            AhapError::Unsupported => ReadError(format!("AHAP method not advertised: {method}")),
            _ => ReadError(format!("AHAP {method} unavailable")),
        })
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
        automatic_continuation_supported(&self.policy.harness, &self.capabilities())
    }

    pub(super) fn advertises_mode(&self, mode: &str) -> bool {
        self.capabilities()
            .get("deliveryModes")
            .and_then(Value::as_array)
            .is_some_and(|modes| modes.iter().any(|value| value.as_str() == Some(mode)))
    }

    pub(super) fn mutation_ready(&self) -> bool {
        ["init", "sendMessage", "getSession", "getSessionMessages"]
            .iter()
            .all(|method| self.client.supports(method))
    }

    pub(super) fn read_snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        if !self.matches(target) {
            return Err(ReadError("wrong instance".into()));
        }
        let cold_queue = self.policy.harness == "zcode"
            && self.automatic_continuation_supported()
            && self.client.supports("getQueuedContinuationState");
        let result = match self.raw_call(
            if cold_queue {
                "getQueuedContinuationState"
            } else {
                "getSession"
            },
            json!({"id":target.native_session_id}),
        ) {
            Ok(result) => result,
            Err(error) => match unreadable_chatgpt_status(&self.policy.harness, &target.native_session_id) {
                Some(open) => {
                    crate::application::log_queue::line(format!("deliver: chatgpt status unreadable ({}); the chat stays open for a queued send", error.0));
                    open
                }
                None => return Err(error),
            },
        };
        if result.get("id").and_then(Value::as_str) != Some(target.native_session_id.as_str())
            || result.get("harness").and_then(Value::as_str) != Some(self.policy.harness.as_str())
        {
            return Err(ReadError("AHAP session identity mismatch".into()));
        }
        let status = result.get("status").and_then(Value::as_str);
        let cold_preparable = (cold_queue && zcode_cold_preparable(&result, &target.native_session_id))
            || chatgpt_cold_openable(&result, &self.policy.harness);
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
        let caps = self.capabilities();
        let modes = caps.get("deliveryModes").and_then(Value::as_array);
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

    pub(super) fn matches(&self, a: &SessionAddress) -> bool {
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
    ) -> Result<crate::adapters::browser::BrowserAttachment, ReadError> {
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
        let data: crate::adapters::browser::BrowserAttachment = serde_json::from_value(Value::Object(fields))
            .map_err(|_| ReadError("invalid attachment data".into()))?;
        data.validate().map_err(|e| ReadError(e.into()))?;
        Ok(data)
    }
}
