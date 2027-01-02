use super::OwnerPolicy;
use herder::{
    application::{
        human_request::{
            Kind, Question, Record, Scope, Store, continuation, delivery_key, notice_answer,
            choices::{KEPT_UNCONFIRMED, choices, owner_answer},
        },
        scoped_stop::{ScopedAuthority, create_prompt::FreshSessionGrantPolicy},
    },
    auth::identity::{Caller, ConnectionIdentity, Grant},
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
    let panel_target = match &op {
        HumanRequest::ListForPanel { instance_ref, host_id, harness }
        | HumanRequest::DeliverKeptForPanel { instance_ref, host_id, harness } => Some((instance_ref, host_id, harness)),
        _ => None,
    };
    if let Some((instance_ref, host_id, harness)) = panel_target {
        if principal.id != policy.principal || instance_ref != &policy.instance.instance_id
            || host_id != &policy.instance.node.0 || harness != &policy.harness
        {
            return Err("unauthorized");
        }
        let path = policy.db.with_extension("human-requests.sqlite");
        let current = |scope: &Scope| -> Option<Grant> {
            let session = SessionRef(scope.session_ref.clone());
            let grant = policy.session_read_grant(&principal.id, &policy.instance, &session).ok()??;
            let (address,generation) = authority.resolve_session_read(identity, std::slice::from_ref(&grant), &session, &policy.instance).ok()?;
            (generation == scope.generation && address.native_session_id == scope.native_session_id
                && address.instance == policy.instance).then_some(grant)
        };
        if matches!(op, HumanRequest::DeliverKeptForPanel { .. }) {
            // Apart from the inbox read: one slow chat never holds up the list.
            // Each kept answer is claimed with a growing pause and goes out under
            // its stable delivery key, so a sent one is found, never sent twice.
            if !path.exists() { return Ok(json!({"attempted":0})); }
            let due = Store::open(&path)?.claim_due(&principal.id.0, instance_ref, unix_now())?;
            let mut attempted = 0;
            for (scope, record) in due {
                let (Some(grant), Some(text)) = (current(&scope), record.owner_answer.clone()) else { continue; };
                attempted += 1;
                let _ = settle(identity, writer, authority, adapter, mode, &[grant], &path, &scope, record, text).await;
            }
            return Ok(json!({"attempted":attempted}));
        }
        let Some(store) = Store::open_for_panel(&path)? else {return Ok(json!({"questions":[],"partial":false}));};
        let (records, partial) = store.pending_for_panel(&principal.id.0, instance_ref, 500)?;
        let kept = store.kept_unconfirmed(&principal.id.0, instance_ref, 500)?;
        drop(store);
        let mut questions = Vec::new();
        for (scope, record) in records {
            if current(&scope).is_none() { continue; }
            questions.push(panel_row(instance_ref, host_id, harness, &scope, &record));
        }
        for (scope, record) in kept {
            if current(&scope).is_none() { continue; }
            questions.push(kept_row(instance_ref, host_id, harness, &scope, &record));
        }
        return Ok(json!({"questions":questions,"partial":partial}));
    }
    if matches!(&op, HumanRequest::CodexListForPanel{..}|HumanRequest::CodexAnswerForPanel{..}|HumanRequest::ClaudeListForPanel{..}|HumanRequest::ClaudeAnswerForPanel{..}) { return Err("unsupported"); }
    if let HumanRequest::AnswerForPanel { instance_ref, host_id, harness, .. } = &op {
        if principal.id != policy.principal || instance_ref != &policy.instance.instance_id
            || host_id != &policy.instance.node.0 || harness != &policy.harness
        {
            return Err("unauthorized");
        }
    }
    let session = SessionRef(match &op {
        // The calling session, when herder knows it, needs no session_ref.
        HumanRequest::Create { session_ref: Some(session_ref), .. } => session_ref.clone(),
        HumanRequest::Create { session_ref: None, .. } => identity
            .require_self(None)
            .map_err(|_| "session_ref_required")?
            .0
            .clone(),
        HumanRequest::AnswerForPanel { session_ref, .. }
        | HumanRequest::Get { session_ref, .. }
        | HumanRequest::Resolve { session_ref, .. }
        | HumanRequest::ResolveInteractive { session_ref, .. } => session_ref.clone(),
        HumanRequest::ListForPanel { .. } | HumanRequest::DeliverKeptForPanel { .. } | HumanRequest::CodexListForPanel{..} | HumanRequest::CodexAnswerForPanel{..}|HumanRequest::ClaudeListForPanel{..}|HumanRequest::ClaudeAnswerForPanel{..} => unreachable!(),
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
    if let HumanRequest::AnswerForPanel { native_session_id, .. } = &op {
        if native_session_id != &scope.native_session_id {
            return Err("scope_changed");
        }
    }
    let path = policy.db.with_extension("human-requests.sqlite");
    let store = Store::open(&path)?;
    let (id, reference) = match op {
        HumanRequest::ListForPanel { .. } | HumanRequest::DeliverKeptForPanel { .. } | HumanRequest::CodexListForPanel{..} | HumanRequest::CodexAnswerForPanel{..}|HumanRequest::ClaudeListForPanel{..}|HumanRequest::ClaudeAnswerForPanel{..} => unreachable!(),
        HumanRequest::AnswerForPanel { id, answers, .. } => {
            let record = store.get(&scope, &id)?;
            if !answered_in_inbox(&record) {
                return Err("protected_answer_channel");
            }
            let text = owner_answer(&record.question.question, &record.question.choices, &answers)?;
            let kept = store.admit_owner(&scope, &id, &text, unix_now())?;
            if kept.status == "cancelled" || kept.owner_answer.as_deref() != Some(text.as_str()) {
                return Ok(json!({"status":"already_closed"}));
            }
            if kept.receipt.is_some() {
                return Ok(json!({"status":"resolved"}));
            }
            drop(store);
            let result = settle(identity, writer, authority, adapter, mode, &grants, &path, &scope, kept, text).await?;
            return Ok(answer_status(&result));
        }
        HumanRequest::Create {
            request_key,
            question,
            kind,
            incident_ref,
            options,
            multi,
            allow_free_text,
            ..
        } => {
            let kind = kind.unwrap_or_default();
            let choices = choices(options, multi, allow_free_text)?;
            if kind == Kind::Secret && !choices.is_plain() {
                // A secret answer stays with Notice Place and is never pressed in the inbox.
                return Err("secret_without_options");
            }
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
                    kind,
                    incident_ref,
                    choices,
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
    let message = continuation(&id, &scope.session_ref);
    settle(identity, writer, authority, adapter, mode, &grants, &path, &scope, record, message).await
}

/// Delivers one message for an admitted request under its stable key and keeps
/// the receipt. A lost acknowledgement is looked up, never sent blindly again.
#[allow(clippy::too_many_arguments)]
async fn settle(
    identity: &ConnectionIdentity,
    writer: &dyn ApplicationPort,
    authority: &ScopedAuthority,
    adapter: &impl herder::domain::adapter::NativeSessionReader,
    mode: SendMode,
    grants: &[Grant],
    path: &std::path::Path,
    scope: &Scope,
    record: Record,
    message: String,
) -> Result<Value> {
    let id = record.request_id.clone();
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
                    message,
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
            .reconcile_delivery_task(identity, grants, task, adapter)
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
            Store::open(path)?.confirm(scope, &id, &evidence["native_receipt"])?,
            false,
        ));
    }
    Ok(
        json!({"request":view(record,false)["request"],"complete":false,"delivery_state":evidence["state"],"request_key":key}),
    )
}

/// The inbox row of an ordinary request. A user question is answered right
/// there; a secret one stays read-only with Notice Place and shows no text.
fn panel_row(instance_ref: &str, host_id: &str, harness: &str, scope: &Scope, record: &Record) -> Value {
    let user = record.question.kind == Kind::User;
    let writable = answered_in_inbox(record);
    let mut item = json!({
        "id":format!("human_request:{instance_ref}:{}",record.request_id), "kind":record.question.kind,
        "source":"human_request", "status":"pending", "read_only":!writable,
        "session":{"hostId":host_id,"harness":harness,"nativeSessionId":scope.native_session_id}
    });
    if user {
        item["question"] = json!(record.question.question);
        // Only a plain agent question, not a protected Notice Place request.
        if !writable && record.question.incident_ref.is_none() {
            item["reply_in_chat"] = json!(true);
        }
    }
    if writable {
        let c = &record.question.choices;
        item["options"] = json!(c.options);
        item["multi"] = json!(c.multi);
        item["allow_free_text"] = json!(c.allow_free_text);
    }
    item
}

/// An answer the owner gave whose delivery is not confirmed yet: shown
/// read-only, never as an open question, until the receipt is there.
fn kept_row(instance_ref: &str, host_id: &str, harness: &str, scope: &Scope, record: &Record) -> Value {
    let mut item = panel_row(instance_ref, host_id, harness, scope, record);
    item["read_only"] = json!(true);
    item["delivery"] = json!("unconfirmed");
    item.as_object_mut().map(|o| o.remove("reply_in_chat"));
    item["question"] = json!(format!("{KEPT_UNCONFIRMED}. Вопрос: {}", record.question.question));
    for key in ["options", "multi", "allow_free_text"] { item.as_object_mut().map(|o| o.remove(key)); }
    item
}

fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Only a user question asked through human_request_create; a secret, a
/// chat binding or a permission herder filed itself keeps its own path.
fn answered_in_inbox(record: &Record) -> bool {
    record.question.kind == Kind::User
        && record.question.choices.in_inbox
        && !record.question.incident_ref.as_deref().is_some_and(|s| s.starts_with("chatgpt-binding:"))
}

/// What the inbox tells the owner: delivered with a receipt, or not seen yet.
fn answer_status(result: &Value) -> Value {
    if result["request"]["receipt"].is_null() {
        json!({"status":"submitted_unconfirmed","delivery":result["delivery_status"].as_str().or(result["delivery_state"].as_str())})
    } else {
        json!({"status":"resolved"})
    }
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
        record.owner_answer.as_deref().or(record.resolution_ref.as_deref())
    } else {
        None
    };
    json!({"request":{"request_id":record.request_id,"kind":record.question.kind,"question":record.question.question,
        "incident_ref":record.question.incident_ref,"status":record.status,"receipt":record.receipt},
        "answer_ref":answer,"resolution_event":record.resolution_ref.is_some().then(||json!({"event":"human_request.resolved","request_id":record.request_id,"request_key":delivery_key(&record.request_id)}))})
}

#[cfg(test)]
#[path = "owner_human_request_tests.rs"]
mod tests;
