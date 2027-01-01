//! Scoped task server routing for task-eligible tools.

use super::super::mcp_create::model_fallback::carry_warnings;
use super::types::*;
use super::working::*;
use crate::{
    application::{completion::STORED_SEND_REFUSED, scoped_stop::ScopedAuthority},
    auth::identity::{ConnectionIdentity, Grant},
    domain::address::SessionRef,
    mcp::catalog,
    mcp::transport::{ApplicationPort, NativeServer},
};
use rmcp::model::{CallToolResult, GetTaskResult, TaskPayload};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;

fn callback_refusal(content: Option<&Value>) -> &'static str {
    let code = content.and_then(|v| v["code"].as_str());
    match code {
        Some("delivery_refused") if content.is_some_and(|v| {
            v["effect"] == "none" && v["reason"] == "mode_requires_idle"
        }) => "parent_busy",
        Some("delivery_refused") if content.is_some_and(|v| v["effect"] == "none") => "delivery_refused_not_sent",
        Some("adapter_refused") if content.is_some_and(|v| v["effect"] == "none") => STORED_SEND_REFUSED,
        Some("idempotency_conflict") => "idempotency_conflict",
        Some("delivery_blocked") => "delivery_blocked",
        Some("legacy_migration_quarantined") => "legacy_migration_quarantined",
        _ => "delivery_refused",
    }
}

/// The outcome of a stored send. A refusal that proves nothing was written stays
/// the answer to its key forever, so it must not look like a lost confirmation.
fn settled_callback(is_error: bool, content: Option<Value>) -> Result<Value, &'static str> {
    match content {
        Some(receipt) if !is_error && receipt["outcome"] == "confirmed" => Ok(receipt),
        Some(refusal) if is_error && refusal["effect"] == "none" => Err(STORED_SEND_REFUSED),
        _ => Err("delivery_unconfirmed"),
    }
}

impl ScopedTaskServer {
    /// Cheap identity: true when both servers were built from the same owner application.
    pub fn same_as(&self, other: &Self) -> bool {
        self.inner.same_application(&other.inner)
    }

    /// Both scopes must come from the same authenticated principal. A node
    /// credential, an unknown caller, or declared request metadata cannot
    /// authorize cross-instance automatic role assignment.
    pub fn same_principal_as(&self, other: &Self) -> bool {
        use crate::auth::identity::Caller;
        matches!((self.identity.caller(), other.identity.caller()),
            (Caller::Principal(a), Caller::Principal(b)) if a.id == b.id && !a.id.0.is_empty())
    }

    /// Creation keys live in the registry, not in the native chat transcript.
    pub fn first_answer_chat(&self, session: &str) -> rusqlite::Result<bool> {
        rusqlite::Connection::open_with_flags(&self.authority.db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?
            .query_row("SELECT EXISTS(SELECT 1 FROM intents WHERE request_key GLOB 'first-*' AND native_receipt IS NOT NULL AND json_valid(native_receipt) AND json_extract(native_receipt,'$.session_ref')=?1)", [session], |row| row.get(0))
    }

    /// Same per-instance read grant as the multi-owner MCP router.
    pub fn knows_session(
        &self,
        instance: &crate::domain::address::InstanceRef,
        session: &str,
    ) -> Option<bool> {
        let crate::auth::identity::Caller::Principal(principal) = self.identity.caller() else {
            return None;
        };
        self.create_policy
            .as_ref()?
            .session_read_grant(&principal.id, instance, &SessionRef(session.into()))
            .ok()
            .map(|grant| grant.is_some())
    }

    /// Identity and grants are issued by the same trusted ingress as the inner
    /// NativeServer; request metadata is never used to establish either.
    pub fn new(
        identity: ConnectionIdentity,
        grants: Vec<Grant>,
        authority: Arc<ScopedAuthority>,
        application: Arc<dyn ApplicationPort>,
    ) -> Self {
        Self {
            forms: None,
            question_adapter: None,
            inner: NativeServer::with_connection_identity(identity.clone(), application)
                .with_owner_isolation(),
            identity,
            grants,
            authority,
            create_policy: None,
            reconciler: None,
        }
    }
    pub fn with_question_adapter(mut self, adapter:Option<super::QuestionAdapter>)->Self {
        self.question_adapter=adapter;
        self
    }
    pub fn question_adapter(&self)->Option<super::QuestionAdapter>{self.question_adapter}
    pub fn with_forms(mut self, reader:crate::adapters::opencode::read::OpenCodeSessionReader)->Self {
        self.forms=Some(reader);
        self
    }
    pub fn panel_forms(&self)->Option<&crate::adapters::opencode::read::OpenCodeSessionReader>{
        match self.identity.caller() {
            crate::auth::identity::Caller::Principal(_) => self.forms.as_ref(),
            _=>None,
        }
    }
    pub(crate) fn next_codex_cloud_poll(&self) -> Result<Option<u64>, &'static str> {
        super::super::codex_cloud::next_poll(&self.authority)
    }

    pub async fn poll_codex_cloud(&self) {
        super::super::codex_cloud::tick(self.authority.clone()).await;
    }

    pub fn set_node_read_slots(&mut self, slots: Arc<tokio::sync::Semaphore>) {
        self.inner.set_node_read_slots(slots);
    }
    pub fn set_node_slots(&mut self, slots: Arc<tokio::sync::Semaphore>) {
        self.inner.set_node_slots(slots);
    }
    pub fn with_request_limit(mut self, limit: usize) -> Self {
        self.inner.set_owner_request_limit(limit);
        self
    }
    pub fn with_owner_label(mut self, label: String) -> Self {
        self.inner.set_owner_label(label);
        self
    }
    pub fn with_create_queue(mut self, create: Arc<dyn ApplicationPort>) -> Self {
        self.inner.set_create_queue_application(create);
        self
    }
    pub fn with_saturated_stop_hold(mut self) -> Self {
        self.inner.enable_saturated_stop_hold();
        self
    }

    /// Read-only routing lookup. A multi-instance ingress must select exactly
    /// one owner before invoking reconciliation; this method performs no native I/O.
    pub fn has_task(&self, id: &str) -> Result<bool, ()> {
        match self.authority.current_task_read_grants(
            &self.identity,
            &self.grants,
            id,
            self.create_policy.as_deref(),
        ) {
            // A task of another owner's session is simply not routed here; only
            // its exact instance grant names this owner. A shared store can
            // hold a task for every owner, so a denial is not a store error.
            Err(super::super::GateError::Invalid) => Ok(false),
            Err(_) => Err(()),
            Ok(Some(grants)) => self
                .authority
                .get_delivery_task(&self.identity, &grants, id)
                .map(|task| task.is_some())
                .map_err(|_| ()),
            Ok(None) => match self.authority.get_create_task_with_policy(
                &self.identity,
                &self.grants,
                id,
                self.create_policy.as_deref(),
            ) {
                Ok(task) => Ok(task.is_some()),
                Err(super::super::GateError::Invalid) => Ok(false),
                Err(_) => Err(()),
            },
        }
    }

    pub fn with_reconciler(
        mut self,
        reconciler: Arc<dyn super::super::task_reconcile::TaskReconciler>,
    ) -> Self {
        self.reconciler = Some(reconciler);
        self
    }
    pub fn with_create_policy(
        mut self,
        policy: Arc<dyn super::super::create_prompt::FreshSessionGrantPolicy + Send + Sync>,
    ) -> Self {
        self.create_policy = Some(policy);
        self
    }

    /// Deliver one parent wake through the same authorized application path
    /// used by ordinary clients. The stable key is derived from the child
    /// event and parent identity so a crashed attempt never replays; the
    /// ledger already rejects changed content under a reused key.
    pub async fn callback_deliver(
        &self,
        parent: &SessionRef,
        key: &str,
        message: &str,
        mode: catalog::DeliveryMode,
    ) -> Result<Value, &'static str> {
        let request_key = format!(
            "callback:{}",
            Sha256::digest(key.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        );
        let request = catalog::Request::Deliver(catalog::Deliver::Session {
            settings: None,
            attachments: None,
            session_ref: parent.0.clone(),
            message: message.to_owned(),
            mode,
            request_key,
            sender: None,
            expected_turn: None,
        });
        let dispatched = catalog::Dispatched {
            request,
            access: catalog::Access::Mutate,
        };
        // Reuse the same isolated application path the inner server uses,
        // including the owner admission slots, timeouts and no-replay fence.
        let result = match self.inner.call_application_entry(dispatched).await {
            Some(result) => result,
            None => return Err("delivery_unavailable"),
        };
        if result.is_error == Some(true) {
            let code = result
                .structured_content
                .as_ref()
                .and_then(|v| v.get("code"))
                .and_then(Value::as_str)
                .unwrap_or("delivery_refused");
            let class = callback_refusal(result.structured_content.as_ref());
            // Occupancy is a definite, retryable pre-send observation, not an error.
            if class != "parent_busy" {
                crate::application::log_queue::line(format!("parent callback delivery refused: {code}"));
            }
            return Err(class);
        }
        let handle = result
            .structured_content
            .as_ref()
            .ok_or("missing_delivery_task")?;
        let (id, false) = Self::task_id(handle).ok_or("missing_delivery_task")? else {
            return Err("invalid_delivery_task");
        };
        self.reconcile_task(id).await;
        let Some(task) = self
            .task_result(id, false)
            .map_err(|_| "task_unavailable")?
        else {
            return Err("task_unavailable");
        };
        let TaskPayload::Completed { result } = task.task.payload else {
            return Err("delivery_unconfirmed");
        };
        let result = serde_json::from_value::<CallToolResult>(Value::Object(result))
            .map_err(|_| "invalid_delivery_result")?;
        settled_callback(result.is_error == Some(true), result.structured_content)
    }

    pub(super) async fn reconcile_task(&self, id: &str) {
        if let Some(reconciler) = &self.reconciler {
            let reconciler = reconciler.clone();
            let identity = self.identity.clone();
            let grants = self.grants.clone();
            let task_id = id.to_owned();
            let policy = self.create_policy.clone();
            let _ = tokio::task::spawn_blocking(move || {
                reconciler.reconcile(identity, grants, task_id, policy)
            })
            .await;
        }
    }

    pub(super) fn task_id(content: &Value) -> Option<(&str, bool)> {
        if let Some(id) = content.get("_herder_delivery_task").and_then(Value::as_str) {
            Some((id, false))
        } else {
            content
                .get("_herder_create_task")
                .and_then(Value::as_str)
                .map(|id| (id, true))
        }
    }

    pub(super) fn task_result(
        &self,
        id: &str,
        is_create: bool,
    ) -> Result<Option<GetTaskResult>, ()> {
        let lookup = if is_create {
            self.authority.get_create_task_with_policy(
                &self.identity,
                &self.grants,
                id,
                self.create_policy.as_deref(),
            )
        } else {
            match self.authority.current_task_read_grants(
                &self.identity,
                &self.grants,
                id,
                self.create_policy.as_deref(),
            ) {
                Ok(Some(grants)) => self
                    .authority
                    .get_delivery_task(&self.identity, &grants, id),
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            }
        };
        lookup.map_err(|_| ())
    }

    /// Run a panel operation through the same owner limits and durable receipt path as MCP.
    pub async fn panel_call(
        &self,
        request: crate::mcp::catalog::Dispatched,
    ) -> Option<CallToolResult> {
        let result = self.inner.call_application_entry(request).await?;
        if result.is_error != Some(true)
            && let Some(handle) = result.structured_content.as_ref()
            && let Some((id, is_create)) = Self::task_id(handle)
        {
            return Some(carry_warnings(self.completed_tool_result(id, is_create).await, handle));
        }
        Some(result)
    }

    /// Internal owner panel read, never exposed as a public MCP action.
    pub async fn panel_human_requests(&self, instance_ref: String, host_id: String, harness: String) -> Option<CallToolResult> {
        self.inner.call_application_entry(catalog::Dispatched {
            request: catalog::Request::HumanRequest(catalog::HumanRequest::ListForPanel {
                instance_ref, host_id, harness,
            }),
            access: catalog::Access::Read,
        }).await
    }

    /// Internal: deliver owner answers kept but not confirmed yet. Called
    /// apart from the inbox read so a slow chat never holds up the list.
    pub async fn panel_human_deliver_kept(&self, instance_ref: String, host_id: String, harness: String) -> Option<CallToolResult> {
        self.inner.call_application_entry(catalog::Dispatched {
            request: catalog::Request::HumanRequest(catalog::HumanRequest::DeliverKeptForPanel { instance_ref, host_id, harness }),
            access: catalog::Access::Mutate,
        }).await
    }

    /// Internal owner panel answer to an ordinary user question; herder keeps
    /// the answer and delivers it once into the asking session.
    pub async fn panel_human_answer(&self,instance_ref:String,host_id:String,harness:String,
        session_ref:String,native_session_id:String,id:String,answers:Vec<String>)->Option<CallToolResult> {
        self.inner.call_application_entry(catalog::Dispatched {
            request:catalog::Request::HumanRequest(catalog::HumanRequest::AnswerForPanel {instance_ref,host_id,harness,session_ref,native_session_id,id,answers}),
            access:catalog::Access::Mutate,
        }).await
    }

    pub async fn panel_codex_questions(&self,instance_ref:String,host_id:String,harness:String)->Option<CallToolResult> {
        self.inner.call_application_entry(catalog::Dispatched {
            request:catalog::Request::HumanRequest(catalog::HumanRequest::CodexListForPanel {instance_ref,host_id,harness}),
            access:catalog::Access::Read,
        }).await
    }
    pub async fn panel_codex_answer(&self,instance_ref:String,host_id:String,harness:String,
        session_ref:String,native_session_id:String,id:String,answers:std::collections::BTreeMap<String,String>)->Option<CallToolResult> {
        self.inner.call_application_entry(catalog::Dispatched {
            request:catalog::Request::HumanRequest(catalog::HumanRequest::CodexAnswerForPanel {instance_ref,host_id,harness,session_ref,native_session_id,id,answers}),
            access:catalog::Access::Mutate,
        }).await
    }

    pub async fn panel_claude_questions(&self,instance_ref:String,host_id:String,harness:String)->Option<CallToolResult>{
        self.inner.call_application_entry(catalog::Dispatched{
            request:catalog::Request::HumanRequest(catalog::HumanRequest::ClaudeListForPanel{instance_ref,host_id,harness}),
            access:catalog::Access::Read,
        }).await
    }
    pub async fn panel_claude_answer(&self,instance_ref:String,host_id:String,harness:String,session_ref:String,
        native_session_id:String,id:String,answers:std::collections::BTreeMap<String,Vec<String>>)->Option<CallToolResult>{
        self.inner.call_application_entry(catalog::Dispatched{
            request:catalog::Request::HumanRequest(catalog::HumanRequest::ClaudeAnswerForPanel{
                instance_ref,host_id,harness,session_ref,native_session_id,id,answers}),
            access:catalog::Access::Mutate,
        }).await
    }

    /// Internal panel-only read: the typed variant cannot be decoded from MCP input.
    pub async fn panel_permission_state(
        &self, session_ref: String, instance_ref: String, host_id: String,
        harness: String, native_session_id: String,
    ) -> Option<CallToolResult> {
        self.inner.call_application_entry(catalog::Dispatched {
            request: catalog::Request::Session(catalog::Session::PermissionStateForPanel {
                session_ref, instance_ref, host_id, harness, native_session_id,
            }),
            access: catalog::Access::Read,
        }).await
    }

    /// Internal owner-bound permission action only (not a public MCP schema).
    pub async fn panel_permission_reply(
        &self, session_ref: String, instance_ref: String, host_id: String,
        harness: String, native_session_id: String, permission_id: String, decision: Option<String>, detail_hash: Option<String>,
    ) -> Option<CallToolResult> {
        let access = if decision.is_some() { catalog::Access::Mutate } else { catalog::Access::Read };
        self.inner.call_application_entry(catalog::Dispatched {
            request: catalog::Request::Session(catalog::Session::PermissionReplyForPanel {
                session_ref, instance_ref, host_id, harness, native_session_id, permission_id, decision, detail_hash,
            }), access,
        }).await
    }

    /// Internal exact owner-bound rename, not a discoverable MCP tool.
    pub async fn panel_rename(&self, session_ref:String, instance_ref:String, host_id:String, harness:String, native_session_id:String,
        operation_id:Option<String>, expected_prior_title:Option<String>, title:Option<String>, prior_unknown_acknowledged:bool) -> Option<CallToolResult> {
        let access=if operation_id.is_some(){catalog::Access::Mutate}else{catalog::Access::Read};
        self.inner.call_application_entry(catalog::Dispatched{request:catalog::Request::Session(catalog::Session::RenameForPanel{
            session_ref,instance_ref,host_id,harness,native_session_id,operation_id,expected_prior_title,title,prior_unknown_acknowledged
        }),access}).await
    }

    /// Deliver a verified webhook event through the same owner application
    /// used by the native MCP path.
    pub async fn workflow_trigger(&self, event: Value) -> Option<CallToolResult> {
        self.inner
            .call_application_entry(catalog::Dispatched {
                request: catalog::Request::Workflow(catalog::Workflow::Trigger {
                    event,
                    instance_ref: None,
                }),
                access: catalog::Access::Mutate,
            })
            .await
    }
    /// Internal ingress only; the verified operation has no public MCP action.
    pub async fn coderabbit_finding(
        &self,
        repository_id: u64,
        comment_id: u64,
        delivery: String,
        args: Value,
    ) -> Option<CallToolResult> {
        self.inner
            .call_application_entry(catalog::Dispatched {
                request: catalog::Request::Workflow(catalog::Workflow::VerifiedCodeRabbit {
                    repository_id,
                    comment_id,
                    delivery,
                    args,
                }),
                access: catalog::Access::Mutate,
            })
            .await
    }

    pub(super) async fn completed_tool_result(&self, id: &str, is_create: bool) -> CallToolResult {
        // Ordinary MCP clients do not poll `tasks/get`. Reconcile the same
        // durable task before returning, then project its completed tool
        // result into the normal `tools/call` envelope. The reconciler only
        // reads native evidence and never submits a second mutation.
        super::settle::until_settled(super::settle::pauses(is_create), || async {
            self.reconcile_task(id).await;
            self.task_result(id, is_create).ok().flatten().is_some_and(|task| matches!(task.task.payload, TaskPayload::Completed { .. }))
        })
        .await;
        let task = self.task_result(id, is_create).ok().flatten();
        let still_working = task
            .as_ref()
            .is_some_and(|task| matches!(task.task.payload, TaskPayload::Working));
        let mut result = if is_create && still_working {
            working_create_result(
                id,
                self.authority
                    .create_session_ref(&self.identity, &self.grants, id)
                    .as_deref(),
            )
        } else {
            Self::ordinary_result(task, id)
        };
        // A session_create that still waits for its turn already knows what will
        // happen to the notification, or why nothing will be sent.
        if is_create
            && let (Some(callback), Some(content)) = (
                self.authority
                    .create_callback(&self.identity, &self.grants, id),
                result.structured_content.as_mut(),
            )
        {
            content["callback"] = callback;
        }
        result
    }

    pub(super) fn ordinary_result(task: Option<GetTaskResult>, task_id: &str) -> CallToolResult {
        if let Some(task) = task
            && let TaskPayload::Completed { result } = task.task.payload
            && let Ok(result) = serde_json::from_value::<CallToolResult>(Value::Object(result))
        {
            return result;
        }
        let mut diagnostic = serde_json::to_value(crate::error::Diagnostic::outcome_unknown(None))
            .expect("static diagnostic");
        diagnostic["task_ref"] = json!(task_id);
        diagnostic["message"] = json!(
            "durable mutation was admitted but its native receipt is not yet confirmed; inspect the stored task before retrying"
        );
        CallToolResult::structured_error(diagnostic)
    }
}

#[cfg(test)]
mod callback_refusal_tests {
    use super::*;

    #[test]
    fn only_a_definite_idle_mode_refusal_is_parent_busy() {
        for (content, expected) in [
            (json!({"code":"delivery_refused","effect":"none","reason":"mode_requires_idle"}), "parent_busy"),
            (json!({"code":"delivery_refused","effect":"unknown","reason":"mode_requires_idle"}), "delivery_refused"),
            (json!({"code":"delivery_refused","reason":"mode_requires_idle"}), "delivery_refused"),
            (json!({"code":"delivery_refused","effect":"none","reason":"other"}), "delivery_refused_not_sent"),
            (json!({"code":"idempotency_conflict","effect":"none","reason":"mode_requires_idle"}), "idempotency_conflict"),
            (json!({"code":"adapter_refused","effect":"none"}), STORED_SEND_REFUSED),
            (json!({"code":"adapter_refused","effect":"unknown"}), "delivery_refused"),
            (json!({"code":"delivery_blocked"}), "delivery_blocked"),
            (json!({"code":"legacy_migration_quarantined"}), "legacy_migration_quarantined"),
        ] {
            assert_eq!(callback_refusal(Some(&content)), expected);
        }
        assert_eq!(callback_refusal(None), "delivery_refused");
    }

    #[test]
    fn only_a_proven_refusal_frees_the_key_of_a_stored_send() {
        for (is_error, content, expected) in [
            (false, json!({"outcome":"confirmed"}), Ok(json!({"outcome":"confirmed"}))),
            (true, json!({"code":"adapter_refused","effect":"none"}), Err(STORED_SEND_REFUSED)),
            (true, json!({"code":"outcome_unknown","effect":"unknown"}), Err("delivery_unconfirmed")),
            (true, json!({"outcome":"confirmed"}), Err("delivery_unconfirmed")),
        ] {
            assert_eq!(settled_callback(is_error, Some(content)), expected);
        }
        assert_eq!(settled_callback(true, None), Err("delivery_unconfirmed"));
    }
}
