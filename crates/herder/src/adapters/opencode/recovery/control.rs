use super::*;

impl OpenCodeSessionControl {
    pub async fn read_recovery_boundary(
        &self,
        target: &SessionAddress,
    ) -> Result<Option<RecoveryBoundary>, ReadError> {
        self.check_recovery_target(target)?;
        Ok(self
            .recovery_observation(target, None, self.recovery_deadline())
            .await?
            .map(|observed| observed.boundary))
    }

    pub async fn submit_recovery(
        &self,
        target: &SessionAddress,
        boundary: &RecoveryBoundary,
        route: &RecoveryRoute,
        permit: RecoveryPermit<'_>,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.check_recovery_target(target).map_err(read_refusal)?;
        let sid = target.native_session_id.as_str();
        let id = recovery_id(sid, &key.0);
        recovery_step(RecoveryStepInput::Input {
            valid_key: id.is_some(),
            message,
            reserve: permit.reserve,
            route,
        })?;
        let id = id.expect("validated recovery request key");
        let model = route.model.as_deref().expect("validated recovery model");
        recovery_step(RecoveryStepInput::Permission {
            checkpoint: RecoveryCheckpoint::Initial,
            permitted: (permit.still_allowed)(),
        })?;
        let deadline = self.recovery_deadline();
        let plan = recovery_plan(boundary, route, model);
        let before = self
            .recovery_observation(target, None, deadline)
            .await
            .map_err(read_refusal)?;
        recovery_step(RecoveryStepInput::Before {
            boundary,
            observed: before.as_ref(),
        })?;
        let before = before.expect("validated recovery observation");
        let confirmed = self
            .verify_recovery_quota(
                &permit,
                route,
                model,
                &boundary.cwd,
                plan.needs_quota,
                deadline,
            )
            .await;
        recovery_step(RecoveryStepInput::QuotaVerified {
            checkpoint: QuotaCheckpoint::Before,
            confirmed,
        })?;

        let previous = plan.switch.then_some(&before.model);
        let base = session_path(sid);
        if plan.switch {
            // Keep each permission observation after the preceding gate: callbacks
            // must not run when an earlier state observation already refused.
            let observed = self
                .recovery_observation(target, None, deadline)
                .await
                .map_err(read_refusal)?;
            recovery_step(RecoveryStepInput::BeforeModel {
                boundary,
                before: &before,
                observed: observed.as_ref(),
            })?;
            recovery_step(RecoveryStepInput::Permission {
                checkpoint: RecoveryCheckpoint::Model,
                permitted: (permit.still_allowed)(),
            })?;
            recovery_step(RecoveryStepInput::Permission {
                checkpoint: RecoveryCheckpoint::Model,
                permitted: quota_still_available(&permit),
            })?;
            let request = self
                .connection()
                .request(READ_ID, Method::POST, &format!("{base}/model"))
                .map_err(|_| definitely_not_sent("could not build OpenCode model selection"))?
                .json(&json!({"model": {"providerID": route.provider, "id": model}}));
            let switched = timeout_at(deadline, request.send()).await;
            let status = switched
                .ok()
                .and_then(Result::ok)
                .map(|response| response.status().as_u16());
            recovery_step(RecoveryStepInput::ModelAck { status })?;
            let confirmed = self
                .verify_recovery_quota(
                    &permit,
                    route,
                    model,
                    &boundary.cwd,
                    plan.needs_quota,
                    deadline,
                )
                .await;
            recovery_step(RecoveryStepInput::QuotaVerified {
                checkpoint: QuotaCheckpoint::AfterModel,
                confirmed,
            })?;
        }

        let ready = self
            .recovery_observation(target, previous, deadline)
            .await
            .map_err(read_refusal)?;
        recovery_step(RecoveryStepInput::BeforeAdmission {
            boundary,
            before: &before,
            route,
            model,
            switch: plan.switch,
            observed: ready.as_ref(),
        })?;
        recovery_step(RecoveryStepInput::Permission {
            checkpoint: RecoveryCheckpoint::Admission,
            permitted: (permit.still_allowed)(),
        })?;
        recovery_step(RecoveryStepInput::Permission {
            checkpoint: RecoveryCheckpoint::Admission,
            permitted: quota_still_available(&permit),
        })?;
        // Read the same monotonic clock at the original final boundary. Passing
        // Duration retains sub-millisecond precision without a clock in the core.
        let remaining = deadline.saturating_duration_since(Instant::now());
        recovery_step(RecoveryStepInput::Budget { remaining })?;

        self.submit_synthetic(target, message, key, id, deadline)
            .await
    }

    /// Admit automatic continuation through the synthetic queue, bypassing user prompt hooks.
    pub async fn submit_automatic_continuation(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        if plan.mode != SendMode::Queue {
            return Err(definitely_not_sent(
                "OpenCode automatic continuation requires synthetic queue",
            ));
        }
        if message.trim().is_empty() || message.len() > MAX_MESSAGE_BYTES {
            return Err(definitely_not_sent("invalid OpenCode continuation input"));
        }
        let target = &plan.target;
        self.check_recovery_target(target).map_err(read_refusal)?;
        let id = recovery_id(&target.native_session_id, &key.0)
            .ok_or_else(|| definitely_not_sent("invalid OpenCode continuation request key"))?;
        let deadline = self.recovery_deadline();
        let api = timeout_at(deadline, self.connection().read_api())
            .await
            .ok()
            .and_then(Result::ok)
            .ok_or_else(|| {
                definitely_not_sent("OpenCode synthetic queue capability is unconfirmed")
            })?;
        if !api.has_synthetic_queue {
            return Err(definitely_not_sent(
                "OpenCode synthetic route is unavailable",
            ));
        }
        self.submit_synthetic(target, message, key, id, deadline)
            .await
    }

    pub(super) async fn submit_synthetic(
        &self,
        target: &SessionAddress,
        message: &str,
        key: &RequestKey,
        id: String,
        deadline: Instant,
    ) -> Result<Admission, SubmitError> {
        let sid = target.native_session_id.as_str();
        let request = self
            .connection()
            .request(
                READ_ID,
                Method::POST,
                &format!("{}/synthetic", session_path(sid)),
            )
            .map_err(|_| definitely_not_sent("could not build OpenCode synthetic input"))?
            .json(&json!({
                "id": id,
                "text": message,
                "description": DESCRIPTION,
                "metadata": {
                    "agentHerderInputId": key.0,
                    "agentHerderSessionId": sid,
                    "agentHerderContinuation": CONTINUATION,
                },
                "delivery": "queue",
                "resume": true,
            }));
        let unconfirmed = || outcome_unknown(None, "OpenCode synthetic admission is unconfirmed");
        let wire = timeout_at(deadline, async {
            let response = request.send().await.map_err(|_| unconfirmed())?;
            match response.status() {
                StatusCode::NOT_FOUND | StatusCode::METHOD_NOT_ALLOWED => Err(definitely_not_sent(
                    "OpenCode synthetic route or target is unavailable",
                )),
                StatusCode::OK => response
                    .json::<Envelope<Value>>()
                    .await
                    .map_err(|_| unconfirmed()),
                _ => Err(unconfirmed()),
            }
        })
        .await
        .map_err(|_| unconfirmed())??;
        if !inbox_matches(&wire.data, sid, &id, &key.0, Some(message)) {
            return Err(unconfirmed());
        }
        Ok(Admission::from(native_receipt(target, id)))
    }

    /// Recover an ACK from the exact projected message or the durable pending inbox.
    pub async fn recover_recovery_admission(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        self.check_recovery_target(target)?;
        let sid = target.native_session_id.as_str();
        let Some(id) = recovery_id(sid, &key.0) else {
            return Ok(None);
        };
        let deadline = self.recovery_deadline();
        if self.delivered_recovery(target, &id, deadline).await? {
            return Ok(Some(native_receipt(target, id)));
        }

        let inbox: Vec<Value> = self
            .recovery_get(&format!("{}/inbox", session_path(sid)), deadline)
            .await?;
        let mut items = inbox.iter().filter(|item| item["id"].as_str() == Some(&id));
        if let Some(item) = items.next() {
            if items.next().is_some() || !inbox_matches(item, sid, &id, &key.0, None) {
                return Err(ReadError(
                    "OpenCode pending synthetic receipt does not match".into(),
                ));
            }
        } else if !self.delivered_recovery(target, &id, deadline).await? {
            // The item can move from the inbox to history between the two reads.
            return Ok(None);
        }
        Ok(Some(native_receipt(target, id)))
    }

    /// True only after the exact synthetic input has materialized in the transcript.
    pub async fn reconcile_recovery_receipt(
        &self,
        receipt: &NativeReceipt,
    ) -> Result<bool, ReadError> {
        self.check_recovery_target(&receipt.target)?;
        if !valid_recovery_id(&receipt.native_id) {
            return Ok(false);
        }
        self.delivered_recovery(
            &receipt.target,
            &receipt.native_id,
            self.recovery_deadline(),
        )
        .await
    }

    pub(super) async fn delivered_recovery(
        &self,
        target: &SessionAddress,
        id: &str,
        deadline: Instant,
    ) -> Result<bool, ReadError> {
        let sid = target.native_session_id.as_str();
        let path = format!("{}/message/{id}", session_path(sid));
        let request = self
            .connection()
            .request(READ_ID, Method::GET, &path)
            .map_err(|_| ReadError("could not build OpenCode recovery read".into()))?;
        timeout_at(deadline, async {
            let response = request.send().await.map_err(|_| read_unavailable())?;
            match response.status() {
                StatusCode::OK => {
                    let wire: Envelope<Value> =
                        response.json().await.map_err(|_| read_unavailable())?;
                    let row = wire.data;
                    let key = row["metadata"]["agentHerderInputId"].as_str();
                    if row["type"] == "synthetic"
                        && row["id"].as_str() == Some(id)
                        && valid_frame_time(&row).is_some()
                        && row["text"].as_str().is_some_and(|text| !text.is_empty())
                        && row["description"] == DESCRIPTION
                        && row
                            .get("sessionID")
                            .is_none_or(|actual| actual.as_str() == Some(sid))
                        && key.is_some_and(|key| scoped_metadata(&row["metadata"], sid, id, key))
                    {
                        Ok(true)
                    } else {
                        Err(ReadError(
                            "OpenCode delivered synthetic receipt does not match".into(),
                        ))
                    }
                }
                StatusCode::NOT_FOUND => {
                    let error: Value = response.json().await.map_err(|_| read_unavailable())?;
                    if error["_tag"] == "MessageNotFoundError"
                        && error["sessionID"].as_str() == Some(sid)
                        && error["messageID"].as_str() == Some(id)
                    {
                        Ok(false)
                    } else {
                        Err(read_unavailable())
                    }
                }
                _ => Err(read_unavailable()),
            }
        })
        .await
        .map_err(|_| read_unavailable())?
    }

    pub(super) async fn recovery_observation(
        &self,
        target: &SessionAddress,
        switched_from: Option<&ModelRef>,
        deadline: Instant,
    ) -> Result<Option<Observation>, ReadError> {
        let sid = target.native_session_id.as_str();
        let base = session_path(sid);
        let active = "/api/session/active";
        let (session, drains): (Session, BTreeMap<String, ActiveDrain>) = tokio::try_join!(
            self.recovery_get(&base, deadline),
            self.recovery_get(active, deadline)
        )?;
        if session.id != sid {
            return Err(ReadError(
                "OpenCode recovery read returned a different session".into(),
            ));
        }
        if drains.contains_key(sid) {
            return Ok(None);
        }
        let inbox_path = format!("{base}/inbox");
        let form_path = format!("{base}/form");
        let permission_path = format!("{base}/permission");
        let history_path = format!("{base}/message?limit={RECENT_LIMIT}&order=desc");
        let (inbox, forms, permissions, recent): (Vec<Value>, Vec<Value>, Vec<Value>, Vec<Value>) =
            tokio::try_join!(
                self.recovery_get(&inbox_path, deadline),
                self.recovery_get(&form_path, deadline),
                self.recovery_get(&permission_path, deadline),
                self.recovery_get(&history_path, deadline),
            )?;
        if !inbox.is_empty() || !forms.is_empty() || !permissions.is_empty() {
            return Ok(None);
        }
        let (current, drains): (Session, BTreeMap<String, ActiveDrain>) = tokio::try_join!(
            self.recovery_get(&base, deadline),
            self.recovery_get(active, deadline)
        )?;
        if session != current || drains.contains_key(sid) {
            return Ok(None);
        }
        let mut observed = derive_observation(session, &recent, switched_from);
        if let Some(observed) = &mut observed
            && observed.boundary.last_work_at_ms.is_none()
            && recent.len() == RECENT_LIMIT
        {
            // Repeated recovery attempts filled the short page. Look further back once.
            let path = format!("{base}/message?limit={WORK_LIMIT}&order=desc");
            let history: Vec<Value> = self.recovery_get(&path, deadline).await?;
            observed.boundary.last_work_at_ms = last_work_at_ms(&history);
        }
        Ok(observed)
    }

    pub(super) async fn recovery_get<T: DeserializeOwned>(
        &self,
        path: &str,
        deadline: Instant,
    ) -> Result<T, ReadError> {
        let request = self
            .connection()
            .request(READ_ID, Method::GET, path)
            .map_err(|_| ReadError("could not build OpenCode recovery read".into()))?;
        timeout_at(deadline, async {
            let response = request.send().await.map_err(|_| read_unavailable())?;
            if response.status() != StatusCode::OK {
                return Err(read_unavailable());
            }
            let wire: Envelope<T> = response.json().await.map_err(|_| read_unavailable())?;
            Ok(wire.data)
        })
        .await
        .map_err(|_| read_unavailable())?
    }

    pub(super) async fn verify_recovery_quota(
        &self,
        permit: &RecoveryPermit<'_>,
        route: &RecoveryRoute,
        model: &str,
        cwd: &str,
        required: bool,
        deadline: Instant,
    ) -> bool {
        let Some(proof) = &permit.quota_proof else {
            return !required;
        };
        matches!(
            timeout_at(deadline, self.recovery_credential(&route.provider, model, cwd)).await,
            Ok(Some(ref binding)) if binding == proof.credential && (proof.still_available)()
        )
    }

    pub(super) fn check_recovery_target(&self, target: &SessionAddress) -> Result<(), ReadError> {
        let sid = &target.native_session_id;
        if target.instance != *self.connection().instance()
            || sid.len() > MAX_REQUEST_KEY_BYTES
            || !sid.strip_prefix("ses_").is_some_and(|suffix| {
                !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
            })
        {
            return Err(ReadError("invalid OpenCode recovery target".into()));
        }
        Ok(())
    }

    pub(super) fn recovery_deadline(&self) -> Instant {
        Instant::now() + self.connection().request_timeout().min(TIMEOUT)
    }
}
