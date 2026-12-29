use super::*;
use super::super::mcp_create::model_fallback::carry_warnings;

impl ScopedAuthority {
    /// Record the result before returning its handle to the caller. An error
    /// after native activity remains UNKNOWN; never retry native work here.
    pub(in crate::application::scoped_stop) fn record_create_task(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        instance: &InstanceRef,
        delivery_task: &str,
        root_intent_id: &str,
        request_key: &str,
        specification: SendPayload<'_>,
        options: &super::super::CodexCreateOptions,
        outcome: CreatePromptOutcome,
        warnings: &[Value],
    ) -> Result<String, GateError> {
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let target = serde_json::to_string(instance).map_err(|_| GateError::Invalid)?;
        identity
            .authorize(
                grants,
                &PrivateResource::Resource(format!("instance:{target}")),
                Action::Write,
            )
            .map_err(|_| GateError::Invalid)?;
        let queuing = outcome == CreatePromptOutcome::CreateQueued;
        let (status, session, child, body) = match outcome {
            CreatePromptOutcome::CreatePending | CreatePromptOutcome::CreateQueued => {
                ("working", None, None, None)
            }
            CreatePromptOutcome::CreateQueueFailed {
                code,
                effect,
                reason,
            } => (
                "completed",
                None,
                None,
                Some(result(
                    match reason {
                        Some(body @ serde_json::Value::Object(_)) => body,
                        reason => json!({"code":code,"effect":effect,"reason":reason}),
                    },
                    true,
                )?),
            ),
            CreatePromptOutcome::CreateUnknown => (
                "completed",
                None,
                None,
                Some(result(
                    json!({"create":{"effect":"unknown"},"prompt":{"effect":"unknown"},"diagnostic":Diagnostic::outcome_unknown(None)}),
                    true,
                )?),
            ),
            CreatePromptOutcome::CreateDefinitelyNotSent { reason } => (
                "completed",
                None,
                None,
                Some(result(
                    json!({"create":{"effect":"none"},"prompt":{"effect":"none"},"code":"create_not_sent","reason":reason}),
                    true,
                )?),
            ),
            CreatePromptOutcome::Conflict => return Err(GateError::IdempotencyConflict),
            unknown @ (CreatePromptOutcome::DeliveryUnknownOrBlocked { .. }
            | CreatePromptOutcome::BindingQuestion { .. }) => {
                let (s, question) = match unknown {
                    CreatePromptOutcome::BindingQuestion { session, question } => {
                        (session.0, Some(question))
                    }
                    CreatePromptOutcome::DeliveryUnknownOrBlocked { session } => (session.0, None),
                    _ => unreachable!(),
                };
                let mut body = json!({"create":{"effect":"confirmed","session_ref":s},"prompt":Diagnostic::outcome_unknown(None)});
                if let Some(q) = question {
                    body["human_request"] = q;
                }
                (
                    "completed",
                    Some(s),
                    Some(delivery_task.to_owned()),
                    Some(result(body, true)?),
                )
            }
            CreatePromptOutcome::DeliveryTurnFailed {session,diagnostic} => {
                let s=session.0;
                ("completed",Some(s.clone()),Some(delivery_task.to_owned()),
                    Some(result(json!({"create":{"effect":"confirmed","session_ref":s},"prompt":diagnostic}),true)?))
            }
            CreatePromptOutcome::DeliveryBrowserOutcomeUnknown {
                session,
                diagnostic,
            } => {
                let s = session.0;
                (
                    "completed",
                    Some(s.clone()),
                    Some(delivery_task.to_owned()),
                    Some(result(
                        json!({"create":{"effect":"confirmed","session_ref":s},"prompt":Diagnostic::browser_send_unknown(Some(diagnostic))}),
                        true,
                    )?),
                )
            }
            CreatePromptOutcome::DeliveryNotSent {
                session,
                diagnostic,
            } => {
                let s = session.0;
                (
                    "completed",
                    Some(s.clone()),
                    None,
                    Some(result(
                        json!({"create":{"effect":"confirmed","session_ref":s},"prompt":diagnostic}),
                        true,
                    )?),
                )
            }
            CreatePromptOutcome::DeliveryDefinitelyNotSent { session, reason } => {
                let s = session.0;
                (
                    "completed",
                    Some(s.clone()),
                    None,
                    Some(result(
                        json!({"create":{"effect":"confirmed","session_ref":s},"prompt":{"code":"adapter_refused","reason":reason,"effect":"none","retry":"forbidden"}}),
                        true,
                    )?),
                )
            }
            CreatePromptOutcome::StoppedBeforeHandoff { session } => {
                let s = session.0;
                (
                    "completed",
                    Some(s.clone()),
                    None,
                    Some(result(
                        json!({"create":{"effect":"confirmed","session_ref":s},"prompt":{"code":"human_stop_active","effect":"none","retry":"forbidden"}}),
                        true,
                    )?),
                )
            }
            CreatePromptOutcome::Admitted { session, receipt, .. } if options.parent.is_some() => (
                "completed", Some(session.0.clone()), None,
                Some(result(json!({
                    "create":{"effect":"confirmed","session_ref":session.0,"parent":options.parent},
                    "prompt":{"effect":"confirmed","native_input_message_id":receipt.native_id}
                }), false)?),
            ),
            CreatePromptOutcome::Admitted { session, .. } => (
                "working",
                Some(session.0),
                Some(delivery_task.to_owned()),
                None,
            ),
        };
        let payload_hash = options.payload_hash(instance, specification);
        // A conflicting replay can be rejected without waiting for the writer gate.
        // Recheck under the gate below before publishing any new reservation.
        if queuing {
            let snapshot = self.read_snapshot()?;
            let bound = super::super::create_recovery::queued_create_payload(
                snapshot.connection(),
                &principal.id,
                instance,
                request_key,
            )?;
            if bound.is_some_and(|hash| hash != payload_hash) {
                return Err(GateError::IdempotencyConflict);
            }
        }
        let (_gate, writer) = self.lock_bounded(Self::ADMISSION_WAIT)?;
        let db = writer.connection();
        let bound = super::super::create_recovery::queued_create_payload(
            db,
            &principal.id,
            instance,
            request_key,
        )?;
        let queue_process = if queuing {
            let native_payload: Option<String> = db.query_row(
                "SELECT payload_hash FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3",
                params![principal.id.0, target, request_key], |r| r.get(0),
            ).optional().map_err(|_| GateError::Store)?;
            if bound.as_ref().is_some_and(|p| p != &payload_hash)
                || native_payload.is_some_and(|p| p != payload_hash)
            {
                return Err(GateError::IdempotencyConflict);
            }
            Some(queue_process()?.to_owned())
        } else {
            None
        };
        let record = Record {
            kind: "fresh_create_prompt_v1".into(),
            instance: instance.clone(),
            session_ref: session,
            delivery_task: child,
            result: confirmation::explain(
                db,
                root_intent_id,
                &principal.id.0,
                &target,
                &payload_hash,
                body,
            )?,
            root_intent_id: Some(root_intent_id.into()),
            queued_payload_bound: queue_process.is_some() || bound.as_ref() == Some(&payload_hash),
            payload_hash: Some(payload_hash),
            queue_process,
            warnings: warnings.to_vec(),
        };
        let raw = serde_json::to_string(&record).map_err(|_| GateError::Store)?;
        let now = super::super::mcp_deliver::utc_now().map_err(|_| GateError::Unavailable)?;
        // Check and publish under the same gate: concurrent replays of the
        // same root and payload must keep one aggregate task handle.
        let existing: Option<String> = writer.connection().query_row(
            "SELECT task_id FROM tasks WHERE principal=?1 AND result_json IS NOT NULL AND json_extract(result_json,'$.kind')='fresh_create_prompt_v1' AND json_extract(result_json,'$.root_intent_id')=?2 AND json_extract(result_json,'$.payload_hash')=?3 ORDER BY rowid DESC LIMIT 1",
            params![principal.id.0, root_intent_id, record.payload_hash],
            |row| row.get(0),
        ).optional().map_err(|_| GateError::Store)?;
        if let Some(id) = existing {
            // Advance the original handle when the root worker supplies its result.
            // A legacy pending aggregate stored a terminal diagnostic with no session.
            writer.connection().execute(
                "UPDATE tasks SET status=?3,updated_at=?4,result_json=?5
                 WHERE task_id=?1 AND principal=?2 AND result_json<>?5
                   AND json_extract(result_json,'$.session_ref') IS NULL
                   AND ((status='working' AND json_extract(result_json,'$.result') IS NULL)
                      OR (status='completed' AND json_extract(result_json,'$.result.structuredContent.effect')='none'
                        AND json_extract(result_json,'$.result.structuredContent.code') IN ('model_catalog_unavailable','unsupported_model'))
                      OR (status='completed' AND json_extract(result_json,'$.result.structuredContent.effect')='unknown'
                        AND json_extract(result_json,'$.result.structuredContent.code')='create_outcome_unknown')
                     OR (status='completed' AND json_extract(result_json,'$.result.structuredContent.create.effect')='unknown'
                       AND (?3<>'working' OR json_extract(?5,'$.session_ref') IS NOT NULL OR EXISTS(
                         SELECT 1 FROM intents WHERE intent_id=?6 AND principal=?2 AND state IN ('prepared','dispatching')))))",
                params![id,principal.id.0,status,now,raw,root_intent_id],
            ).map_err(|_| GateError::Store)?;
            return Ok(id);
        }
        let id = random_task_id()?;
        writer.connection().execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at,result_json) VALUES (?1,?2,?3,?4,?4,?5)",params![id,principal.id.0,status,now,raw]).map_err(|_|GateError::Store)?;
        Ok(id)
    }
    /// Read only the caller's own aggregate task under its exact instance grant.
    /// A linked delivery remains working until exact receipt confirmation is
    /// available to the caller with an independent session read grant.
    pub fn get_create_task(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        id: &str,
    ) -> Result<Option<GetTaskResult>, GateError> {
        self.get_create_task_with_policy(identity, grants, id, None)
    }
    pub fn get_create_task_with_policy(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        id: &str,
        policy: Option<&(dyn super::super::create_prompt::FreshSessionGrantPolicy + Send + Sync)>,
    ) -> Result<Option<GetTaskResult>, GateError> {
        let Caller::Principal(principal) = identity.caller() else {
            return Err(GateError::Invalid);
        };
        let writer = self.read_snapshot()?;
        writer
            .connection()
            .execute_batch("BEGIN DEFERRED")
            .map_err(|_| GateError::Store)?;
        let row:Option<(String,String,String,String)>=writer.connection().query_row("SELECT status,created_at,updated_at,result_json FROM tasks WHERE task_id=?1 AND principal=?2",params![id,principal.id.0],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional().map_err(|_|GateError::Store)?;
        let Some((status, created, updated, raw)) = row else {
            return Ok(None);
        };
        let mut record: Record = match serde_json::from_str(&raw) {
            Ok(r) => r,
            Err(_) => return Ok(None),
        };
        if record.kind != "fresh_create_prompt_v1" {
            return Ok(None);
        }
        if record.session_ref.is_none() {
            record.session_ref = recover_root_session(
                writer.connection(),
                &principal.id,
                &record,
                &self.generation,
            )?;
        }
        let target = serde_json::to_string(&record.instance).map_err(|_| GateError::Store)?;
        identity
            .authorize(
                grants,
                &PrivateResource::Resource(format!("instance:{target}")),
                Action::Write,
            )
            .map_err(|_| GateError::Invalid)?;
        if status == "completed"
            && record.session_ref.is_none()
            && record
                .result
                .as_ref()
                .and_then(|v| v.pointer("/structuredContent/create/effect"))
                .and_then(Value::as_str)
                == Some("unknown")
        {
            let pending: bool = writer
                .connection()
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM intents WHERE intent_id=?1 AND principal=?2
                 AND target=?3 AND payload_hash=?4 AND state IN ('prepared','dispatching')
                 AND native_receipt IS NULL)",
                    params![
                        record.root_intent_id,
                        principal.id.0,
                        target,
                        record.payload_hash
                    ],
                    |row| row.get(0),
                )
                .map_err(|_| GateError::Store)?;
            if pending {
                return Ok(Some(GetTaskResult::new(DetailedTask::new(
                    Task::new(id, TaskStatus::Working, created, updated),
                    TaskPayload::Working,
                ))));
            }
        }
        let child = if status == "working" || status == "completed" && prompt_unknown(&record) {
            linked_delivery(
                writer.connection(),
                &principal.id,
                &record,
                &self.generation,
            )?
        } else {
            record.delivery_task.clone()
        };
        if status == "working"
            && let Some(process) = record.queue_process.as_deref()
            && process != queue_process()?
            && child.is_none()
        {
            let started: bool = writer.connection().query_row(
                "SELECT EXISTS(SELECT 1 FROM intents WHERE intent_id=?1 AND principal=?2 AND target=?3)",
                params![record.root_intent_id, principal.id.0, target],
                |row| row.get(0),
            ).map_err(|_| GateError::Store)?;
            let (code, effect) = if started {
                ("create_outcome_unknown", "unknown")
            } else {
                ("create_queue_interrupted", "none")
            };
            let body = result(json!({"code":code,"effect":effect}), true)?;
            let body = confirmation::present(body, &record.instance.instance_id)?;
            return Ok(Some(GetTaskResult::new(DetailedTask::new(
                Task::new(id, TaskStatus::Completed, created, updated),
                TaskPayload::Completed {
                    result: body.as_object().cloned().ok_or(GateError::Store)?,
                },
            ))));
        }
        // Read while the ledger is open: what will happen to the notification.
        let callback = record.session_ref.as_deref().and_then(|child| {
            crate::application::completion::callback_descriptor(
                writer.connection(),
                child,
                record.delivery_task.as_deref(),
            )
        });
        let session = record.session_ref.clone();
        drop(writer);
        let mut child_grants = grants.to_vec();
        if let (Some(policy), Some(session_ref)) = (policy, session.as_ref()) {
            let exact = crate::domain::address::SessionRef(session_ref.clone());
            if let Ok(Some(grant)) =
                policy.session_read_grant(&principal.id, &record.instance, &exact)
                && grant.principal == principal.id
                && grant.action == Action::Read
                && grant.resource == PrivateResource::Session(exact)
            {
                child_grants.push(grant);
            }
        }
        if status == "completed" {
            if child.is_some() || record.delivery_task.is_some() {
                let exact =
                    crate::domain::address::SessionRef(session.clone().ok_or(GateError::Store)?);
                identity
                    .authorize(
                        &child_grants,
                        &PrivateResource::Session(exact),
                        Action::Read,
                    )
                    .map_err(|_| GateError::Invalid)?;
            }
            let mut visible = record.result.clone().ok_or(GateError::Store)?;
            if prompt_unknown(&record)
                && let (Some(child), Some(session)) = (child.as_ref(), session.as_ref())
                && let Ok(Some(delivery)) = self.get_delivery_task(identity, &child_grants, child)
                && let TaskPayload::Completed {
                    result: child_result,
                } = delivery.task.payload
            {
                let expected = Value::Object(child_result);
                if expected
                    .pointer("/structuredContent/outcome")
                    .and_then(Value::as_str)
                    == Some("confirmed")
                    && expected.get("isError").and_then(Value::as_bool) != Some(true)
                {
                    let writer = self.read_snapshot()?;
                    writer
                        .connection()
                        .execute_batch("BEGIN DEFERRED")
                        .map_err(|_| GateError::Store)?;
                    let unchanged: bool = writer.connection().query_row(
                                    "SELECT EXISTS(SELECT 1 FROM tasks WHERE task_id=?1 AND principal=?2 AND status=?3 AND updated_at=?4 AND result_json=?5)",
                                    params![id, principal.id.0, status, updated, raw], |row| row.get(0),
                                ).map_err(|_| GateError::Store)?;
                    if !unchanged
                        || linked_delivery(
                            writer.connection(),
                            &principal.id,
                            &record,
                            &self.generation,
                        )?
                        .as_ref()
                            != Some(child)
                        || !confirmed_child_matches(
                            writer.connection(),
                            &principal.id,
                            child,
                            session,
                            &expected,
                        )?
                    {
                        return Err(GateError::Store);
                    }
                    // This is a read projection. The completed original
                    // parent error record stays byte-for-byte in storage.
                    visible = result(
                        json!({
                            "create": {"effect":"confirmed", "session_ref":session},
                            "prompt": expected["structuredContent"],
                            "reconciliation": {"kind":"native_admission", "original_result_json":raw},
                        }),
                        false,
                    )?;
                }
            }
            visible = confirmation::present(visible, &record.instance.instance_id)?;
            if !record.warnings.is_empty() {
                let done = serde_json::from_value(visible).map_err(|_| GateError::Store)?;
                let done = carry_warnings(done, &json!({"warnings": record.warnings}));
                visible = serde_json::to_value(done).map_err(|_| GateError::Store)?;
            }
            if let Some(callback) = callback {
                visible["structuredContent"]["callback"] = callback;
            }
            let object = visible.as_object().cloned().ok_or(GateError::Store)?;
            return Ok(Some(GetTaskResult::new(DetailedTask::new(
                Task::new(id, TaskStatus::Completed, created, updated),
                TaskPayload::Completed { result: object },
            ))));
        }
        if status != "working" {
            return Err(GateError::Store);
        }
        if let (Some(child), Some(session)) = (child, session)
            && let Ok(Some(d)) = self.get_delivery_task(identity, &child_grants, &child)
            && let TaskPayload::Completed {
                result: child_result,
            } = d.task.payload
        {
            let is_error = child_result
                .get("isError")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let prompt = child_result
                .get("structuredContent")
                .cloned()
                .unwrap_or_else(|| json!({"effect":"unknown"}));
            record.result = Some(result(
                json!({"create":{"effect":"confirmed","session_ref":session},"prompt":prompt}),
                is_error,
            )?);
            let raw = serde_json::to_string(&record).map_err(|_| GateError::Store)?;
            let now = super::super::mcp_deliver::utc_now().map_err(|_| GateError::Unavailable)?;
            let (_guard, writer) = self.lock()?;
            writer.connection().execute("UPDATE tasks SET status='completed',result_json=?3,updated_at=?4 WHERE task_id=?1 AND principal=?2 AND status='working'",params![id,principal.id.0,raw,now]).map_err(|_|GateError::Store)?;
            drop(writer);
            drop(_guard);
            return self.get_create_task_with_policy(identity, grants, id, policy);
        }
        Ok(Some(GetTaskResult::new(DetailedTask::new(
            Task::new(id, TaskStatus::Working, created, updated),
            TaskPayload::Working,
        ))))
    }
}
