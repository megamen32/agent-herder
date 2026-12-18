use super::*;
impl RecoveryControl for CodexControl {
    fn harness(&self) -> &'static str {
        "codex"
    }

    fn instance(&self) -> &InstanceRef {
        self.instance()
    }

    fn mode(&self) -> SendMode {
        SendMode::Start
    }

    fn read_boundary(
        &self,
        target: &SessionAddress,
    ) -> Result<Option<RecoveryBoundary>, ReadError> {
        if target.instance != self.instance || !valid_id(&target.native_session_id) {
            return Err(ReadError("invalid Codex recovery target".into()));
        }
        let deadline = recovery_deadline(self.timeout)?;
        let mut state = self
            .state
            .try_lock()
            .map_err(|_| ReadError("Codex control connection is busy or unavailable".into()))?;
        if self.process.socket_path.is_some() && state.connection.unavailable() {
            // Reopen only before a later read. No failed write is repeated.
            state.recovery_subscriptions.clear();
            state.connection =
                Self::connect(&self.process, remaining_time(deadline)?).map_err(|_| {
                    ReadError("Codex recovery could not reopen the shared app-server".into())
                })?;
        }
        Ok(read_observation(&mut state.connection, target, deadline)?.map(|item| item.boundary))
    }

    /// Read quota from this control's native ChatGPT-backed OpenAI account.
    fn quota(&self, provider: &str, cwd: &str, reserve: u8) -> Option<bool> {
        if provider != "openai" || !Path::new(cwd).is_absolute() || reserve > 100 {
            return None;
        }
        let deadline = recovery_deadline(self.timeout).ok()?;
        let mut state = self.state.try_lock().ok()?;
        read_openai_quota(&mut state.connection, reserve, Some(cwd), deadline)
    }

    fn credential(&self, provider: &str, _model: &str, cwd: &str) -> Option<RecoveryCredential> {
        let deadline = recovery_deadline(self.timeout).ok()?;
        let mut state = self.state.try_lock().ok()?;
        let providers = read_recovery_providers(&mut state.connection, cwd, deadline)?;
        Some(static_responses_route(&providers[provider], provider)?.credential)
    }

    fn same_route_retry(
        &self,
        target: &SessionAddress,
        boundary: &RecoveryBoundary,
    ) -> SameRouteRetry {
        if target.instance != self.instance
            || !matches!(
                boundary.failure,
                RecoveryFailure::Overloaded | RecoveryFailure::Throttled
            )
        {
            return SameRouteRetry::Hold;
        }
        if boundary.failure != RecoveryFailure::Overloaded
            && !custom_provider_id(&boundary.provider)
        {
            return SameRouteRetry::UseQuotaPolicy;
        }
        let (Ok(deadline), Ok(mut state)) =
            (recovery_deadline(self.timeout), self.state.try_lock())
        else {
            return SameRouteRetry::Hold;
        };
        recheck_same_route_retry(&mut state.connection, target, boundary, deadline)
    }

    fn supports_alternate(
        &self,
        target: &SessionAddress,
        boundary: &RecoveryBoundary,
        route: &RecoveryRoute,
    ) -> bool {
        if validate_alternate_route(boundary, route).is_err() || target.instance != self.instance {
            return false;
        }
        let (Ok(deadline), Ok(mut state)) =
            (recovery_deadline(self.timeout), self.state.try_lock())
        else {
            return false;
        };
        if state.owned_threads.contains(&target.native_session_id) {
            return false;
        }
        let own_subscription = state
            .recovery_subscriptions
            .contains(&target.native_session_id);
        let connection = &mut state.connection;
        let thread = read_thread(connection, &target.native_session_id, deadline).ok();
        let thread_ok = thread.as_ref().is_some_and(|thread| {
            (thread["status"]["type"] == "notLoaded"
                || own_subscription && is_quiescent(thread)
                // After our own unsubscribe Codex can expose the cold failed
                // thread as systemError until the next native read settles it.
                || thread["status"]["type"] == "systemError"
                    && thread["canAcceptDirectInput"] == true)
                && thread["modelProvider"] == boundary.provider
        });
        let provider_ok = read_recovery_providers(connection, &boundary.cwd, deadline)
            .is_some_and(|providers| plain_responses_provider(&providers[&boundary.provider]));
        let override_ok = provider_can_be_overridden(connection, &boundary.provider, deadline);
        thread_ok && provider_ok && override_ok
    }

    /// Start a single recovery turn. The caller owns the durable request key
    /// and must reconcile an uncertain result through read-only receipt lookup.
    fn submit(
        &self,
        target: &SessionAddress,
        boundary: &RecoveryBoundary,
        route: &RecoveryRoute,
        permit: RecoveryPermit<'_>,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        let RecoveryPermit {
            reserve,
            quota_proof,
            still_allowed,
        } = permit;
        if target.instance != self.instance
            || reserve > 100
            || !valid_id(&target.native_session_id)
            || !valid_id(&key.0)
            || message.trim().is_empty()
            || !Path::new(&boundary.cwd).is_absolute()
            || !valid_id(&route.provider)
            || route.model.as_deref().is_some_and(|model| !valid_id(model))
        {
            return Err(not_sent("invalid Codex recovery target, route, or input"));
        }
        let alternate = route.provider != boundary.provider || route.model != boundary.model;
        let expected_model = match (
            !alternate,
            boundary.model.as_deref(),
            route.model.as_deref(),
        ) {
            (true, Some(saved), Some(selected)) if saved != selected => {
                return Err(not_sent(
                    "same-provider recovery requires the saved Codex model",
                ));
            }
            (false, _, None) => {
                return Err(not_sent(
                    "alternate Codex recovery requires an explicit model",
                ));
            }
            (true, Some(saved), _) => Some(saved),
            (_, _, selected) => selected,
        };
        if alternate && boundary.failure == RecoveryFailure::Overloaded {
            return Err(not_sent("Codex capacity retry requires its saved route"));
        }
        if alternate {
            validate_alternate_route(boundary, route)?;
        }
        let deadline = recovery_deadline(self.timeout).map_err(read_refusal)?;
        let mut state = self
            .state
            .try_lock()
            .map_err(|_| not_sent("Codex control connection is busy or unavailable"))?;
        let ControlState {
            connection,
            recovery_subscriptions,
            owned_threads,
            ..
        } = &mut *state;

        if !alternate
            && boundary.failure == RecoveryFailure::Quota
            && route.provider == "openai"
            && read_openai_quota(connection, reserve, Some(&boundary.cwd), deadline) == Some(false)
        {
            return Err(not_sent("Codex account quota is exhausted"));
        }

        let child = !boundary.ancestors.is_empty();
        let Some(mut before) =
            read_observation(connection, target, deadline).map_err(read_refusal)?
        else {
            return Err(not_sent(
                "Codex recovery boundary is unavailable before resume",
            ));
        };
        if before.boundary != *boundary {
            return Err(not_sent("Codex recovery boundary changed before resume"));
        }

        let mut params = json!({
            "threadId": target.native_session_id,
            "excludeTurns": true,
        });
        if alternate {
            if !before.unloaded {
                if owned_threads.contains(&target.native_session_id)
                    || !recovery_subscriptions.contains(&target.native_session_id)
                {
                    return Err(not_sent(
                        "Codex alternate recovery requires an unloaded thread; external attachment remains",
                    ));
                }
                // The latest failed turn must be the exact, delivered primary
                // recovery input before this connection gives up its subscription.
                let users = receipt::user_items(
                    connection,
                    &target.native_session_id,
                    &boundary.turn_id,
                    2,
                    deadline,
                )
                .map_err(|_| not_sent("Codex primary receipt read is unavailable"))?;
                let exact_primary = matches!(users.as_slice(), [user]
                    if user["id"].as_str() == Some(boundary.input_item_id.as_str())
                    && user["clientId"].as_str().is_some_and(|key|
                        receipt::staged_recovery_key(key)
                        && key.split(':').nth(2) == Some("primary")));
                if !exact_primary || !still_allowed() {
                    return Err(not_sent(
                        "Codex primary receipt or owner permit is unconfirmed before unsubscribe",
                    ));
                }
                let reply = connection
                    .request(
                        "thread/unsubscribe",
                        json!({"threadId": target.native_session_id}),
                        remaining_time(deadline).map_err(read_refusal)?,
                    )
                    .map_err(|_| not_sent("Codex recovery unsubscribe outcome is unconfirmed"))?;
                if !matches!(
                    reply["status"].as_str(),
                    Some("unsubscribed" | "notSubscribed" | "notLoaded")
                ) {
                    return Err(not_sent("Codex recovery unsubscribe was not acknowledged"));
                }
                // Keep the owner subscription marker until a later scan has
                // verified the cold state. Unsubscribe may be asynchronous,
                // and clearing the marker here would make the same owner look
                // like an external attachment on the next scan.
                return Err(not_sent(
                    "Codex recovery unsubscribed; awaiting verified cold thread",
                ));
            }
            // Use the provider identity already saved by Codex. Replacing its
            // endpoint and bearer in this resume does not write the profile.
            let selected = confirmed_static_route(
                connection,
                &route.provider,
                &boundary.cwd,
                Some(&boundary.provider),
                quota_proof.as_ref(),
                deadline,
            )
            .ok_or_else(|| not_sent("Codex alternate route or available quota is unconfirmed"))?;
            require_cold_thread(connection, target, &before, deadline).map_err(read_refusal)?;
            if child {
                let fresh = read_observation(connection, target, deadline).map_err(read_refusal)?;
                if !fresh.is_some_and(|fresh| fresh.unloaded && before.same_work(&fresh)) {
                    return Err(not_sent("Codex child recovery changed before cold resume"));
                }
            }
            params["modelProvider"] = json!(boundary.provider);
            params["model"] = json!(expected_model);
            params["config"] = selected.overrides(&boundary.provider);
        } else if before.unloaded
            && let Some(model) = expected_model
        {
            // On cold resume Codex can select today's default instead of the
            // model saved on this thread. Keep its original provider binding.
            params["model"] = json!(model);
        }
        if boundary.failure == RecoveryFailure::Overloaded {
            params["model"] = json!(expected_model);
            if let Some(effort) = &before.effort {
                params["config"] = json!({"model_reasoning_effort": effort});
            }
        }
        if !still_allowed() {
            return Err(not_sent("Codex recovery is held before resume"));
        }
        let remaining = remaining_time(deadline).map_err(read_refusal)?;
        // An uncertain resume must stop the sequence. Its error remains UNKNOWN
        // because the native load or route change may have taken effect.
        // A lost resume response can still have created our subscription.
        recovery_subscriptions.insert(target.native_session_id.clone());
        let resumed = connection
            .request("thread/resume", params, remaining)
            .map_err(if alternate {
                map_override_error
            } else {
                map_rpc_error
            })?;
        let resumed_thread = &resumed["thread"];
        let Some(resumed_model) = required_string(&resumed, "model") else {
            return Err(not_sent("Codex resume did not confirm its model"));
        };
        if resumed_thread["id"].as_str() != Some(target.native_session_id.as_str())
            || resumed_thread["cwd"].as_str() != Some(boundary.cwd.as_str())
            || resumed["cwd"].as_str() != Some(boundary.cwd.as_str())
            || resumed_thread["modelProvider"].as_str() != Some(boundary.provider.as_str())
            || resumed["modelProvider"].as_str() != Some(boundary.provider.as_str())
            || !before.matches_thread(resumed_thread, &target.native_session_id)
            || !is_quiescent(resumed_thread)
            || (alternate && resumed_thread["status"]["type"] != "idle")
            || (child && !accepts_child_input(resumed_thread))
            || expected_model.is_some_and(|model| resumed_model != model)
            || (!absent_or_null(resumed_thread, "model")
                && resumed_thread["model"] != resumed_model)
        {
            return Err(not_sent(
                "Codex resume did not confirm the exact thread and route",
            ));
        }

        if alternate
            && confirmed_static_route(
                connection,
                &route.provider,
                &boundary.cwd,
                alternate.then_some(boundary.provider.as_str()),
                quota_proof.as_ref(),
                deadline,
            )
            .is_none()
        {
            return Err(not_sent(
                "Codex recovery credential or quota became unconfirmed after resume",
            ));
        }
        if route.provider == "openai"
            && boundary.failure == RecoveryFailure::Quota
            && read_openai_quota(connection, reserve, Some(&boundary.cwd), deadline) == Some(false)
        {
            return Err(not_sent("Codex account quota changed after resume"));
        }

        // Confirm the child's own boundary and current native ancestors after
        // external quota reads, immediately before the owner's last check.
        let Some(after) = read_observation(connection, target, deadline).map_err(read_refusal)?
        else {
            return Err(not_sent(
                "Codex recovery boundary is unavailable after resume",
            ));
        };
        // A formerly unknown model can become visible when the thread is loaded.
        if alternate || boundary.model.is_some() || after.boundary.model.is_some() {
            before.boundary.model = Some(resumed_model.to_owned());
        }
        if !after.same_work(&before) || ((alternate || child) && after.unloaded) {
            return Err(not_sent("Codex recovery boundary changed after resume"));
        }
        if !alternate
            && (boundary.failure == RecoveryFailure::Overloaded
                || (custom_provider_id(&boundary.provider)
                    && boundary.failure == RecoveryFailure::Throttled))
            && matches!(
                recheck_same_route_retry(connection, target, &after.boundary, deadline),
                SameRouteRetry::Hold
            )
        {
            return Err(not_sent("Codex same-route retry is not ready after resume"));
        }
        if !still_allowed() {
            return Err(not_sent("Codex recovery is held before turn start"));
        }

        let remaining = remaining_time(deadline).map_err(read_refusal)?;
        let mut params = json!({
            "threadId": target.native_session_id,
            "input": [{"type": "text", "text": message}],
            "clientUserMessageId": key.0,
        });
        if boundary.failure == RecoveryFailure::Overloaded {
            params["model"] = json!(expected_model);
            if let Some(effort) = before
                .effort
                .as_deref()
                .or_else(|| resumed["reasoningEffort"].as_str())
            {
                params["effort"] = json!(effort);
            }
        }
        if alternate {
            // `thread/resume` pins the route configuration, while the native
            // turn must also receive the selected model explicitly. Without
            // this field Codex can reuse the failed thread's model silently.
            params["model"] = json!(expected_model);
        }
        if let Some(parent) = after.boundary.ancestors.first() {
            params["parentTurnId"] = json!(parent.turn_id);
            params["rootTurnId"] = json!(after.root_turn_id);
        }
        let started = connection
            .request("turn/start", params, remaining)
            .map_err(map_rpc_error)?;
        let turn = &started["turn"];
        let native_id = required_string(turn, "id").filter(|id| {
            *id != boundary.turn_id
                && after
                    .boundary
                    .ancestors
                    .iter()
                    .all(|parent| parent.turn_id != *id)
                && (!child
                    || (turn["rootTurnId"].as_str() == after.root_turn_id.as_deref()
                        && Some(*id) != after.root_turn_id.as_deref()))
        });
        if let Some(native_id) = native_id.filter(|_| turn["status"] == "inProgress") {
            return Ok(Admission::from(NativeReceipt {
                target: target.clone(),
                native_id: native_id.to_owned(),
            }));
        }
        Err(SubmitError::OutcomeUnknown {
            receipt: None,
            reason: "Codex turn/start did not confirm a new native recovery turn".into(),
        })
    }
}

impl CodexControl {
    /// Reattach an authorized, idle thread selected by a durable owner binding.
    /// The external turn/start entry point still requires a controller binding.
    pub fn reattach_idle_thread(&self, target: &SessionAddress) -> Result<(), SubmitError> {
        if target.instance != self.instance || target.native_session_id.is_empty() {
            return Err(not_sent("Codex reattach instance mismatch"));
        }
        let id = &target.native_session_id;
        let mut state = self
            .state
            .try_lock()
            .map_err(|_| not_sent("Codex reattach control busy"))?;
        if state.owned_threads.contains(id) {
            return Ok(());
        }
        let deadline = Instant::now() + self.timeout;
        let remaining = || deadline.saturating_duration_since(Instant::now());
        let read = state
            .connection
            .request(
                "thread/read",
                json!({"threadId":id,"includeTurns":true}),
                remaining(),
            )
            .map_err(map_rpc_error)?;
        let thread = &read["thread"];
        if thread["id"] != *id || !is_quiescent(thread) {
            return Err(not_sent("Codex reattach target is unavailable or busy"));
        }
        let last = thread["turns"].as_array().and_then(|turns| turns.last());
        let last_id = last
            .and_then(|turn| required_string(turn, "id"))
            .ok_or_else(|| not_sent("Missing Codex turn boundary"))?;
        if !matches!(
            last.and_then(|turn| turn["status"].as_str()),
            Some("completed" | "failed" | "interrupted")
        ) {
            return Err(not_sent("Codex turn is still active"));
        }
        let provider = required_string(thread, "modelProvider")
            .ok_or_else(|| not_sent("Missing Codex provider"))?;
        let cwd = required_string(thread, "cwd")
            .filter(|path| Path::new(path).is_absolute())
            .ok_or_else(|| not_sent("Missing Codex working directory"))?;
        let mut params = json!({"threadId":id,"modelProvider":provider,"cwd":cwd});
        if let Some(model) = required_string(thread, "model") {
            params["model"] = json!(model);
        }
        let resumed = state
            .connection
            .request("thread/resume", params, remaining())
            .map_err(map_rpc_error)?;
        let after = &resumed["thread"];
        if after["id"] != *id
            || !is_quiescent(after)
            || after["cwd"] != cwd
            || resumed["modelProvider"] != provider
            || after["turns"]
                .as_array()
                .and_then(|turns| turns.last())
                .and_then(|t| required_string(t, "id"))
                != Some(last_id)
        {
            return Err(not_sent("Codex thread changed during reattach"));
        }
        state.owned_threads.insert(id.clone());
        Ok(())
    }
}
