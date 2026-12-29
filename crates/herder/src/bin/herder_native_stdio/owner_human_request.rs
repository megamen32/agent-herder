use super::OwnerPolicy;
use herder::{
    application::{
        human_request::{
            Kind, Question, Record, Scope, Store, continuation, delivery_key, notice_answer,
        },
        scoped_stop::{ScopedAuthority, create_prompt::FreshSessionGrantPolicy},
    },
    auth::identity::{Caller, ConnectionIdentity},
    domain::{adapter::SendMode, address::SessionRef},
    mcp::{
        catalog::{Deliver, DeliveryMode, HumanRequest, Request},
        transport::ApplicationPort,
    },
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};

type Result<T> = std::result::Result<T, &'static str>;

pub(crate) async fn call(
    identity: &ConnectionIdentity,
    op: HumanRequest,
    policy: &OwnerPolicy,
    authority: &ScopedAuthority,
    mode: SendMode,
    writer: &dyn ApplicationPort,
    adapter: &impl herder::domain::adapter::NativeSessionReader,
) -> CallToolResult {
    match handle(identity, op, policy, authority, mode, writer, adapter).await {
        Ok(value) => CallToolResult::structured(value),
        Err(code) => CallToolResult::structured_error(json!({"code":code})),
    }
}

async fn handle(
    identity: &ConnectionIdentity,
    op: HumanRequest,
    policy: &OwnerPolicy,
    authority: &ScopedAuthority,
    mode: SendMode,
    writer: &dyn ApplicationPort,
    adapter: &impl herder::domain::adapter::NativeSessionReader,
) -> Result<Value> {
    let Caller::Principal(principal) = identity.caller() else {
        return Err("unauthorized");
    };
    if let HumanRequest::ListForPanel { instance_ref, host_id, harness } = &op {
        if principal.id != policy.principal || instance_ref != &policy.instance.instance_id
            || host_id != &policy.instance.node.0 || harness != &policy.harness
        {
            return Err("unauthorized");
        }
        let path = policy.db.with_extension("human-requests.sqlite");
        let Some(store) = Store::open_for_panel(&path)? else {return Ok(json!({"questions":[],"partial":false}));};
        let (records, partial) = store.pending_for_panel(&principal.id.0, instance_ref, 500)?;
        let mut questions = Vec::new();
        for (scope, record) in records {
            let session = SessionRef(scope.session_ref.clone());
            let Some(grant) = policy.session_read_grant(&principal.id, &policy.instance, &session)
                .map_err(|_| "scope_unavailable")? else { continue; };
            let Ok((address,generation)) = authority.resolve_session_read(identity, &[grant], &session, &policy.instance)
                else { continue; };
            if generation != scope.generation || address.native_session_id != scope.native_session_id
                || address.instance != policy.instance { continue; }
            let mut item = json!({
                "id":format!("human_request:{instance_ref}:{}",record.request_id), "kind":record.question.kind,
                "source":"human_request", "status":"pending", "read_only":true,
                "session":{"hostId":host_id,"harness":harness,"nativeSessionId":scope.native_session_id}
            });
            if record.question.kind == Kind::User { item["question"] = json!(record.question.question); }
            questions.push(item);
        }
        return Ok(json!({"questions":questions,"partial":partial}));
    }
    if matches!(&op, HumanRequest::CodexListForPanel{..}|HumanRequest::CodexAnswerForPanel{..}|HumanRequest::ClaudeListForPanel{..}|HumanRequest::ClaudeAnswerForPanel{..}) { return Err("unsupported"); }
    let session = SessionRef(match &op {
        HumanRequest::Create { session_ref, .. }
        | HumanRequest::Get { session_ref, .. }
        | HumanRequest::Resolve { session_ref, .. }
        | HumanRequest::ResolveInteractive { session_ref, .. } => session_ref.clone(),
        HumanRequest::ListForPanel { .. } | HumanRequest::CodexListForPanel{..} | HumanRequest::CodexAnswerForPanel{..}|HumanRequest::ClaudeListForPanel{..}|HumanRequest::ClaudeAnswerForPanel{..} => unreachable!(),
    });
    let grant = policy
        .session_read_grant(&principal.id, &policy.instance, &session)
        .map_err(|_| "scope_unavailable")?
        .ok_or("unauthorized")?;
    let grants = [grant];
    let (address, generation) = authority
        .resolve_session_read(identity, &grants, &session, &policy.instance)
        .map_err(|_| "unauthorized")?;
    if !matches!(op, HumanRequest::Get { .. }) {
        let write = policy
            .session_write_grant(&principal.id, &policy.instance, &session)
            .map_err(|_| "scope_unavailable")?
            .ok_or("unauthorized")?;
        authority
            .resolve_session(identity, &[write], &session, &policy.instance)
            .map_err(|_| "unauthorized")?;
        if authority
            .human_stop_held(identity, &grants, &session, &policy.instance)
            .map_err(|_| "scope_unavailable")?
        {
            return Err("human_stop_held");
        }
    }
    let scope = Scope {
        principal: principal.id.0.clone(),
        generation,
        instance: policy.instance.instance_id.clone(),
        session_ref: session.0.clone(),
        native_session_id: address.native_session_id.clone(),
    };
    let path = policy.db.with_extension("human-requests.sqlite");
    let store = Store::open(&path)?;
    let (id, reference) = match op {
        HumanRequest::ListForPanel { .. } | HumanRequest::CodexListForPanel{..} | HumanRequest::CodexAnswerForPanel{..}|HumanRequest::ClaudeListForPanel{..}|HumanRequest::ClaudeAnswerForPanel{..} => unreachable!(),
        HumanRequest::Create {
            request_key,
            question,
            kind,
            incident_ref,
            ..
        } => {
            if incident_ref
                .as_deref()
                .is_some_and(|s| s.starts_with("chatgpt-binding:"))
                || request_key.starts_with("binding:")
            {
                return Err("reserved_binding_request");
            }
            // Serialize question creation with automated interrupts of this owner.
            let authority = authority.clone();
            let (_gate, _writer) = tokio::task::spawn_blocking(move || {
                authority.lock_bounded(std::time::Duration::from_secs(5))
            })
            .await
            .map_err(|_| "scope_unavailable")?
            .map_err(|_| "scope_unavailable")?;
            let record = store.create(
                &scope,
                &request_key,
                &Question {
                    question,
                    kind: kind.unwrap_or_default(),
                    incident_ref,
                },
            )?;
            return Ok(view(record, false));
        }
        HumanRequest::Get {
            request_id,
            include_answer,
            ..
        } => {
            let record = if request_id == "pending" {
                store.pending(&scope)?
            } else {
                store.get(&scope, &request_id)?
            };
            let include = include_answer.unwrap_or(false);
            let mut result = view(record.clone(), include);
            if include {
                let workspace = authority
                    .session_workspace(identity, &grants, &session, &policy.instance)
                    .map_err(|_| "scope_unavailable")?
                    .workspace;
                match notice_answer(
                    &record,
                    &policy.harness,
                    &scope.native_session_id,
                    workspace.as_ref().map(|w| w.path.as_str()),
                )
                .await
                {
                    Ok(answer) => result["answer"] = json!(answer),
                    Err(code) => {
                        result["complete"] = json!(false);
                        result["answer_status"] = json!(code);
                    }
                }
            }
            return Ok(result);
        }
        HumanRequest::Resolve {
            request_id,
            resolution_ref,
            ..
        } => (request_id, resolution_ref),
        HumanRequest::ResolveInteractive {
            request_id,
            resolution_ref: Some(reference),
            ..
        } => (request_id, reference),
        HumanRequest::ResolveInteractive {
            request_id,
            resolution_ref: None,
            ..
        } => {
            store.get(&scope, &request_id)?;
            return Ok(
                json!({"status":"input_required","request_id":request_id,"fallback":"human_request.resolve"}),
            );
        }
    };
    let mut pending = store.get(&scope, &id)?;
    if let Some(binding) = pending
        .question
        .incident_ref
        .as_deref()
        .and_then(|s| s.strip_prefix("chatgpt-binding:"))
    {
        if pending.receipt.is_some() {
            return Ok(view(pending, false));
        }
        let (digest, input) = binding.split_once(':').ok_or("invalid_binding")?;
        let workspace = authority
            .session_workspace(identity, &grants, &session, &policy.instance)
            .map_err(|_| "scope_unavailable")?
            .workspace;
        pending.resolution_ref.get_or_insert(reference.clone());
        drop(store);
        let answer = notice_answer(
            &pending,
            &policy.harness,
            &scope.native_session_id,
            workspace.as_ref().map(|w| w.path.as_str()),
        )
        .await?
        .ok_or("answer_pending")?;
        let yes = herder::application::human_request::binding_answer(&answer)?;
        // Serialize the final stop check and binding with HumanStop, after Notice I/O.
        let gate_authority = authority.clone();
        let (_gate, _writer) = tokio::task::spawn_blocking(move || {
            gate_authority.lock_bounded(std::time::Duration::from_secs(5))
        })
        .await
        .map_err(|_| "scope_unavailable")?
        .map_err(|_| "scope_unavailable")?;
        let (current, generation) = authority
            .resolve_session_read(identity, &grants, &session, &policy.instance)
            .map_err(|_| "scope_unavailable")?;
        if current != address || generation != scope.generation {
            return Err("scope_changed");
        }
        let store = Store::open(&path)?;
        if authority
            .human_stop_held(identity, &grants, &session, &policy.instance)
            .map_err(|_| "scope_unavailable")?
        {
            return Err("human_stop_held");
        }
        let record = store.admit(&scope, &id, &reference)?;
        if record.receipt.is_some() {
            return Ok(view(record,false));
        }
        if record.resolution_ref != pending.resolution_ref {
            return Err("resolution_changed");
        }
        let receipt = if yes {
            let Some(candidate) = adapter.chatgpt_binding(&address, input, Some(digest)) else {
                return Ok(
                    json!({"status":"input_required","request":view(record,false)["request"],"message":"Не вижу разговор. Откройте его в исходной вкладке и повторите проверку."}),
                );
            };
            if candidate["bound"] != true {
                let question =
                    herder::application::human_request::binding_question(&candidate, input)
                        .ok_or("invalid_candidate")?;
                let next = store.supersede(
                    &scope,
                    &id,
                    &format!("binding:{id}:{}", candidate["digest"]),
                    &question,
                )?;
                return Ok(view(next, false));
            }
            candidate
        } else {
            json!({"bound":false})
        };
        return Ok(view(store.confirm(&scope, &id, &receipt)?, false));
    }
    let record = store.admit(&scope, &id, &reference)?;
    if record.receipt.is_some() {
        return Ok(view(record, false));
    }
    // Drop SQLite handle before invoking an async writer. The committed resolution
    // and stable delivery key survive loss of the writer acknowledgement.
    drop(store);
    let key = delivery_key(&id);
    let lookup = Deliver::Receipt {
        reconcile: false,
        session_ref: scope.session_ref.clone(),
        request_key: key.clone(),
    };
    let mut evidence = deliver(identity, writer, lookup.clone()).await?;
    if evidence["found"] == false {
        let mode = match mode {
            SendMode::Start => DeliveryMode::Start,
            SendMode::Queue => DeliveryMode::Queue,
            _ => return Err("unsupported_delivery_mode"),
        };
        let ack = writer
            .call(
                identity,
                Request::Deliver(Deliver::Session {
                    mode,
                    session_ref: scope.session_ref.clone(),
                    request_key: key.clone(),
                    message: continuation(&id, &scope.session_ref),
                    sender: None,
                    settings: None,
                    attachments: None,
                    expected_turn: None,
                }),
            )
            .await;
        evidence = deliver(identity, writer, lookup.clone()).await?;
        if evidence["found"] == false {
            let code = ack
                .and_then(|response| response.structured_content)
                .and_then(|content| content["code"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "delivery_unavailable".into());
            let mut result = view(record, false);
            result["complete"] = json!(false);
            result["delivery_status"] = json!(code);
            result["request_key"] = json!(key);
            return Ok(result);
        }
    }
    if evidence["found"] == true && evidence["state"] != "confirmed" {
        let task = evidence["task_ref"].as_str().ok_or("receipt_unavailable")?;
        authority
            .reconcile_delivery_task(identity, &grants, task, adapter)
            .await
            .map_err(|_| "receipt_unavailable")?;
        evidence = deliver(identity, writer, lookup).await?;
    }
    if evidence["session_ref"] != scope.session_ref
        || evidence["request_key"] != key
        || evidence["target"]["native_session_id"] != scope.native_session_id
    {
        return Err("receipt_binding_mismatch");
    }
    if evidence["native_receipt"]["native_id"].as_str().is_some() {
        return Ok(view(
            Store::open(&path)?.confirm(&scope, &id, &evidence["native_receipt"])?,
            false,
        ));
    }
    Ok(
        json!({"request":view(record,false)["request"],"complete":false,"delivery_state":evidence["state"],"request_key":key}),
    )
}
async fn deliver(
    identity: &ConnectionIdentity,
    writer: &dyn ApplicationPort,
    lookup: Deliver,
) -> Result<Value> {
    writer
        .call(identity, Request::Deliver(lookup))
        .await
        .filter(|r| r.is_error != Some(true))
        .and_then(|r| r.structured_content)
        .ok_or("receipt_unavailable")
}
fn view(record: Record, include_answer: bool) -> Value {
    let answer = if include_answer && record.question.kind == Kind::User {
        record.resolution_ref.as_deref()
    } else {
        None
    };
    json!({"request":{"request_id":record.request_id,"kind":record.question.kind,"question":record.question.question,
        "incident_ref":record.question.incident_ref,"status":record.status,"receipt":record.receipt},
        "answer_ref":answer,"resolution_event":record.resolution_ref.is_some().then(||json!({"event":"human_request.resolved","request_id":record.request_id,"request_key":delivery_key(&record.request_id)}))})
}
