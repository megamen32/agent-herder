pub(super) mod decide;
#[cfg(test)]
mod decide_tests;
mod intent;
use decide::*;

use super::*;

impl WaitAutomationApplication {
    pub(super) async fn reconcile_rule(
        &self,
        identity: &ConnectionIdentity,
        rule: &WaitRule,
        capability: &tokio::sync::OnceCell<Result<bool>>,
    ) -> Result<Value> {
        let (_, grants) = self.authorized_rule(identity, &rule.rule_ref, false)?;
        let Some(_wake) = wake_lock(&self.authority, &rule.rule_ref)? else {
            return self.snapshot(rule);
        };
        self.ensure_state(rule)?;
        let (mut revision, mut state) = self.read_state(rule)?;
        if let Some(intent) = self.intent_state(rule)? {
            return self
                .reconcile_intent(identity, rule, grants, intent, revision, state)
                .await;
        }
        if state.settled() {
            return self.snapshot(rule);
        }
        let is_cloud_session = cloud_wait_session(&rule.session_ref).is_some();
        let supported = if state.phase == "armed" && !is_cloud_session {
            let result = capability
                .get_or_init(|| self.refresh_automatic_continuation())
                .await;
            *result.as_ref().map_err(|error| *error)?
        } else {
            true
        };
        if continuation_unsupported(&state.phase, is_cloud_session, supported) {
            state.phase = "failed".into();
            state.detail = Some(CONTINUATION_UNSUPPORTED.into());
            state.completed_at = Some(utc_millis(now_ms()?)?);
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        let migration = self
            .authority
            .migration_decision(
                &rule.target.owner.address().instance,
                Some(&rule.target.owner.native_session_id),
                Some(&rule.request_key),
            )
            .map_err(|_| "legacy_migration_unavailable")?;
        if migration.blocked {
            state.detail = Some(migration.reason.into());
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        if retry_decision(recover(Wait::snapshot(rule, &state), None)?)
            == RetryDecision::PreserveUnknown
        {
            state.phase = "delivery_unknown".into();
            state.detail = Some(
                "dispatch admission receipt unavailable; automatic resend is forbidden".into(),
            );
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        match close_decision(None, resume_after::expired(&rule.rule, now_ms()?)?) {
            CloseDecision::Expired => {
                state.cancel("wait_expired");
                let _ = self.state_cas(rule, revision, &state)?;
                return self.snapshot(rule);
            }
            CloseDecision::Continue | CloseDecision::CancelValidation(_) => {}
        }
        match self.validate_proofs(identity, rule) {
            Ok(locked) => drop(locked),
            Err(code) => match close_decision(Some(code), false) {
                CloseDecision::CancelValidation(reason) => {
                    state.cancel(reason);
                    let _ = self.state_cas(rule, revision, &state)?;
                    return self.snapshot(rule);
                }
                _ => return Err(code),
            },
        }
        let external_evidence = self.external_condition(identity, rule).await?;
        match reconcile_trigger(rule.due_unix_ms.is_some(), rule.kind()) {
            ReconcileTrigger::Timer => {
                if !self.timer_ready(rule, revision, &mut state).await? {
                    return self.snapshot(rule);
                }
            }
            ReconcileTrigger::SessionCompletion => {
                let mut detail = None;
                for proof in &rule.dependencies {
                    if state
                        .completed_dependencies
                        .contains_key(&proof.session_ref)
                    {
                        continue;
                    }
                    let source = self.registry.for_proof(identity, proof, false)?;
                    let mut selected = proof.clone();
                    let next = rule.next_dependencies.contains(&proof.session_ref);
                    // A finished baseline is only a baseline for the next turn.
                    // A selected successor stays pinned across restarts.
                    let successor_id = match dependency_turn_selection(
                        next,
                        state.selected_turns.get(&proof.session_ref),
                        proof.native_turn.as_ref(),
                    ) {
                        DependencyTurnSelection::Pinned(pinned) => {
                            selected.native_turn = Some(pinned);
                            None
                        }
                        DependencyTurnSelection::Successor(id) => Some(id),
                        DependencyTurnSelection::Registered => None,
                    };
                    let waiting = dependency_waiting_message(next);
                    let successor = successor_id.as_deref();
                    match source.read_turn(&selected, successor).await {
                        Ok(Some(turn)) => {
                            match dependency_update(
                                successor.is_some(),
                                selected.native_turn.as_ref(),
                                &turn,
                            ) {
                                DependencyUpdate::PinnedAndWaiting => {
                                    state.selected_turns.insert(proof.session_ref.clone(), turn);
                                    detail = Some(waiting.into());
                                }
                                DependencyUpdate::PinnedAndCompleted => {
                                    state
                                        .selected_turns
                                        .insert(proof.session_ref.clone(), turn.clone());
                                    state
                                        .completed_dependencies
                                        .insert(proof.session_ref.clone(), turn);
                                }
                                DependencyUpdate::Completed => {
                                    state
                                        .completed_dependencies
                                        .insert(proof.session_ref.clone(), turn);
                                }
                                DependencyUpdate::Waiting => detail = Some(waiting.into()),
                            }
                        }
                        Ok(None) => detail = Some(waiting.into()),
                        Err(code) => detail = Some(code.into()),
                    }
                }
                state.detail = detail;
                if !self.state_cas(rule, revision, &state)? {
                    return self.snapshot(rule);
                }
                (revision, state) = self.read_state(rule)?;
                if !Wait::snapshot(rule, &state).ready(0) {
                    return self.snapshot(rule);
                }
            }
            ReconcileTrigger::ExternalObservation => {}
        }
        if close_decision(None, resume_after::expired(&rule.rule, now_ms()?)?)
            == CloseDecision::Expired
        {
            state.cancel("wait_expired");
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        if let Some(mut evidence) = external_evidence {
            state.begin_dispatch()?;
            if !self.state_cas(rule, revision, &state)? {
                return self.snapshot(rule);
            }
            let (_revision, state) = self.read_state(rule)?;
            let mut evidence = evidence;
            evidence["rule_ref"] = json!(rule.rule_ref);
            evidence["dependencies"] = json!(state.completed_dependencies);
            let message = format!(
                "{}\n\nHerder completion evidence:\n{}",
                state.wake_message.as_deref().unwrap_or(rule.message()),
                serde_json::to_string(&evidence).map_err(|_| "store_unavailable")?
            );
            let result = self
                .deliver
                .call(
                    identity,
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        settings: None,
                        attachments: None,
                        session_ref: rule.session_ref.clone(),
                        message,
                        mode: self.delivery_mode.clone(),
                        request_key: Self::task_key(rule),
                        sender: None,
                        expected_turn: None,
                    }),
                )
                .await;
            let (revision, mut state) = self.read_state(rule)?;
            if let Some(intent) = self.intent_state(rule)? {
                state.delivery_task = Some(Self::task_id(rule));
                state.apply_intent(rule, &intent)?;
            } else if !state.wake_cancelled {
                let delivery = delivery_decision(
                    result
                        .as_ref()
                        .and_then(|r| r.structured_content.as_ref())
                        .and_then(|v| v.get("effect")),
                );
                state.missing_intent(delivery == DeliveryDecision::Retry);
            }
            if needs_completion_timestamp(&state.phase, state.completed_at.as_deref()) {
                state.completed_at = Some(utc_millis(now_ms()?)?);
            }
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        // Nonblocking pinned gates defer competing admission; foreign dependency
        // gates stay held through handoff, while the parent gate serializes with stop.
        let mut locked = match self.validate_proofs(identity, rule) {
            Ok(v) => v,
            Err(code) => match close_decision(Some(code), false) {
                CloseDecision::CancelValidation(reason) => {
                    state.cancel(reason);
                    let _ = self.state_cas(rule, revision, &state)?;
                    return self.snapshot(rule);
                }
                _ => return Err(code),
            },
        };
        state.begin_dispatch()?;
        if !Self::state_cas_locked(
            &mut wait_sources::locked_for(&mut locked, &rule.target)?.writer,
            rule,
            revision,
            &state,
        )? {
            drop(locked);
            return self.snapshot(rule);
        }
        let mut dependency_guards = Vec::new();
        for held in locked {
            let parent = held.source.authority.db == self.authority.db
                && held.source.authority.generation == self.authority.generation;
            drop(held.writer);
            if parent {
                drop(held.guard)
            } else {
                dependency_guards.push(held.guard)
            }
        }
        let evidence = json!({"kind":rule.kind(),"rule_ref":rule.rule_ref,"due_at":rule.due_unix_ms.map(utc_millis).transpose()?,
            "dependencies":state.completed_dependencies});
        let message = format!(
            "{}\n\nHerder completion evidence:\n{}",
            state.wake_message.as_deref().unwrap_or(rule.message()),
            serde_json::to_string(&evidence).map_err(|_| "store_unavailable")?
        );
        if let Some(session) = cloud_wait_session(&rule.session_ref) {
            let session = session.to_owned();
            let key = Self::task_key(rule);
            let result = tokio::task::spawn_blocking(move || {
                ClaudeWebParent {
                    session_id: &session,
                    sender: &CloudCallbackSender::default(),
                }
                .send_message(
                    &format!("[herder callback] outcome=completed: {message}"),
                    &key,
                )
            })
            .await;
            drop(dependency_guards);
            let (revision, mut state) = self.read_state(rule)?;
            match cloud_send_decision(
                matches!(&result, Ok(Ok(_))),
                result
                    .as_ref()
                    .ok()
                    .and_then(|r| r.as_ref().err())
                    .map(|e| e.code),
            ) {
                CloudSendDecision::Confirmed => {
                    state.phase = "confirmed".into();
                    state.completed_at = Some(utc_millis(now_ms()?)?);
                }
                CloudSendDecision::Failed => {
                    let error = result
                        .as_ref()
                        .expect("failed result")
                        .as_ref()
                        .unwrap_err();
                    state.phase = cloud_failure_phase(error).into();
                    state.detail = Some(error.code.into());
                }
                CloudSendDecision::Unconfirmed => {
                    state.phase = "delivery_unknown".into();
                    state.detail = Some("cloud_send_unconfirmed".into());
                }
            }
            let _ = self.state_cas(rule, revision, &state)?;
            return self.snapshot(rule);
        }
        let result = self
            .deliver
            .call(
                identity,
                catalog::Request::Deliver(catalog::Deliver::Session {
                    settings: None,
                    attachments: None,
                    session_ref: rule.session_ref.clone(),
                    message,
                    mode: self.delivery_mode.clone(),
                    request_key: Self::task_key(rule),
                    sender: None,
                    expected_turn: None,
                }),
            )
            .await;
        drop(dependency_guards);
        let (revision, mut state) = self.read_state(rule)?;
        if let Some(intent) = self.intent_state(rule)? {
            state.delivery_task = Some(Self::task_id(rule));
            state.apply_intent(rule, &intent)?;
        } else if !state.wake_cancelled {
            let delivery = delivery_decision(
                result
                    .as_ref()
                    .and_then(|r| r.structured_content.as_ref())
                    .and_then(|v| v.get("effect")),
            );
            state.missing_intent(delivery == DeliveryDecision::Retry);
        }
        if needs_completion_timestamp(&state.phase, state.completed_at.as_deref()) {
            state.completed_at = Some(utc_millis(now_ms()?)?);
        }
        let _ = self.state_cas(rule, revision, &state)?;
        self.snapshot(rule)
    }
}
