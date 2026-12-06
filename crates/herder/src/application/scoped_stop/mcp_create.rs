//! Authenticated create + prompt application, using only trusted composition.
use crate::{
    application::{
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, GateError, ScopeGenerationIssuer,
            ScopedAuthority,
            create_prompt::{FreshSessionGrantPolicy, create_with_options, delivery_identifiers},
        },
        target::{CreateRequest, SessionRefIssuer},
    },
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrivateResource},
    domain::adapter::{NativeReceipt, NativeSessionReader, Observation, SendPayload},
    error::Diagnostic,
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::sync::Arc;

async fn wait_for_admitted_turn<R: NativeSessionReader>(
    reader: &R,
    receipt: &NativeReceipt,
) -> Option<String> {
    loop {
        match reader.reconcile(receipt).await {
            Ok(Observation::Confirmed { .. }) => return None,
            Ok(Observation::Rejected { .. }) => {
                return Some(
                    reader
                        .rejected_reason(receipt)
                        .await
                        .ok()
                        .flatten()
                        .unwrap_or_else(|| "native turn failed".into()),
                );
            }
            Ok(Observation::Pending { .. }) => {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            Ok(Observation::Unknown { .. }) => {
                return Some("native turn outcome unknown".into());
            }
            Err(error) => return Some(format!("native turn observation failed: {error:?}")),
        }
    }
}

fn input_error(
    code: &'static str,
    field: &'static str,
    issue: &'static str,
    expected: &'static str,
    correction: &'static str,
) -> CallToolResult {
    let diagnostic = crate::error::Diagnostic {
        code,
        field: Some(field),
        received: Some(issue),
        expected: Some(vec![expected]),
        fix: None,
        effect: crate::error::Effect::None,
        retry: crate::error::Retry::SafeSameKey,
        receipt_ref: None,
        diagnostic_ref: None,
    };
    let mut value = serde_json::to_value(diagnostic).expect("static diagnostic");
    value["message"] = json!(issue);
    value["correction"] = json!(correction);
    CallToolResult::structured_error(value)
}

pub struct ScopedCreateApplication<C, I, G, R, D, P> {
    authority: Arc<ScopedAuthority>,
    instance_ref: String,
    named_cwd: Option<std::path::PathBuf>,
    owner: Option<(String, bool)>,
    grants: Vec<Grant>,
    creator: Arc<C>,
    issuer: Arc<I>,
    generations: Arc<G>,
    reader: Arc<R>,
    delivery: Arc<D>,
    policy: Arc<P>,
    jobs: Option<Arc<crate::application::automation_jobs::JobRegistry>>,
    retain_until: String,
}
impl<C, I, G, R, D, P> ScopedCreateApplication<C, I, G, R, D, P> {
    pub fn with_named_cwd(mut self, cwd: Option<std::path::PathBuf>) -> Self {
        self.named_cwd = cwd;
        self
    }
    pub fn with_codex_owner(mut self, principal: String, restrict_cwd: bool) -> Self {
        self.owner = Some((principal, restrict_cwd));
        self
    }

    pub fn with_jobs(
        mut self,
        jobs: Arc<crate::application::automation_jobs::JobRegistry>,
    ) -> Self {
        self.jobs = Some(jobs);
        self
    }
    pub fn new(
        authority: Arc<ScopedAuthority>,
        instance_ref: String,
        grants: Vec<Grant>,
        creator: Arc<C>,
        issuer: Arc<I>,
        generations: Arc<G>,
        reader: Arc<R>,
        delivery: Arc<D>,
        policy: Arc<P>,
        retain_until: String,
    ) -> Result<Self, ()> {
        if instance_ref.is_empty() || retain_until.is_empty() {
            return Err(());
        }
        Ok(Self {
            named_cwd: None,
            owner: None,
            authority,
            instance_ref,
            grants,
            creator,
            issuer,
            generations,
            reader,
            delivery,
            policy,
            jobs: None,
            retain_until,
        })
    }
}
impl<C: BoundedFreshRootCreate, I, G, R, D, P> ScopedCreateApplication<C, I, G, R, D, P> {
    /// The instance catalog is the only list of models a create may name.
    fn check_model(&self, model: Option<&str>) -> Option<CallToolResult> {
        let model = model?;
        let (code, issue, expected, correction) = match self.creator.model_in_catalog(model) {
            Ok(true) => return None,
            Ok(false) => (
                "unsupported_model",
                "model is not in the instance catalog",
                "a model id listed by discover models for this instance",
                "Call discover models for this instance and retry with a listed id.",
            ),
            Err(_) => (
                "model_catalog_unavailable",
                "the instance model catalog could not be read",
                "a reachable instance catalog",
                "Retry, or omit model to use the instance default.",
            ),
        };
        let mut result = input_error(code, "model", issue, expected, correction);
        if let Some(value) = result.structured_content.as_mut() {
            value["model"] = json!(model);
        }
        Some(result)
    }

    fn check_admission(
        &self,
        options: &super::CodexCreateOptions,
        holder: &str,
    ) -> Option<CallToolResult>
    where
        C: BoundedFreshRootCreate,
    {
        match self.creator.admit_create(options, holder) {
            crate::application::model_admission::Admission::Proceed => None,
            crate::application::model_admission::Admission::Queued { position } => {
                self.creator.queue_create(options, holder);
                Some(CallToolResult::structured(json!({
                    "state":"queued",
                    "jobId":holder,
                    "position":position,
                    "effect":"pending"
                })))
            }
            crate::application::model_admission::Admission::Unavailable { reason } => {
                Some(CallToolResult::structured_error(json!({
                    "code":"admission_unavailable",
                    "message":reason,
                    "effect":"none"
                })))
            }
        }
    }
}
impl<C, I, G, R, D, P> ApplicationPort for ScopedCreateApplication<C, I, G, R, D, P>
where
    C: BoundedFreshRootCreate + Send + Sync + 'static,
    I: SessionRefIssuer + Send + Sync + 'static,
    G: ScopeGenerationIssuer + Send + Sync + 'static,
    R: NativeSessionReader + Send + Sync + 'static,
    D: BoundedNativeHandoff + Send + Sync + 'static,
    P: FreshSessionGrantPolicy + Send + Sync + 'static,
{
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let catalog::Request::Create(catalog::Create::Named {
                instance_ref,
                name,
                cwd,
                model,
                reasoning_effort,
                service_tier,
            }) = &request
            {
                let invalid_target = instance_ref != &self.instance_ref
                    || self
                        .named_cwd
                        .as_deref()
                        .is_some_and(|path| path != std::path::Path::new(cwd))
                    || name.is_empty()
                    || !std::path::Path::new(cwd).is_absolute();
                if invalid_target {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_named_target","effect":"none"}),
                    ));
                }
                if let Some(result) = self.check_model(model.as_deref()) {
                    return Some(result);
                }
                let Caller::Principal(principal) = identity.caller() else {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"unauthorized","effect":"none"}),
                    ));
                };
                let key = format!(
                    "named:{}",
                    crate::application::fleet::browser_scope(name, cwd)
                );
                let target = json!([self.creator.instance(), key]).to_string();
                let suffix = crate::application::fleet::browser_scope(&principal.id.0, &target);
                // The durable intent of this named create. A repeat with the
                // same name and cwd recovers it instead of creating a second
                // session.
                let receipt_ref = format!("named-intent:{suffix}");
                let options = super::CodexCreateOptions {
                    name: Some(name.clone()),
                    cwd: Some(cwd.clone()),
                    model: model.clone(),
                    reasoning_effort: reasoning_effort.clone(),
                    service_tier: service_tier.clone(),
                };
                let holder = format!(
                    "mcp-create:named:{}",
                    crate::application::fleet::browser_scope(name, cwd)
                );
                if let Some(result) = self.check_admission(&options, &holder) {
                    return Some(result);
                }
                let authority = self.authority.clone();
                let creator = self.creator.clone();
                let issuer = self.issuer.clone();
                let generations = self.generations.clone();
                let grants = self.grants.clone();
                let identity = identity.clone();
                let retain = self.retain_until.clone();
                let name = name.clone();
                let result = tokio::task::spawn_blocking(move || {
                    let now = super::mcp_deliver::utc_now().map_err(|_| GateError::Unavailable)?;
                    let request = CreateRequest {
                        intent_id: &format!("named-intent:{suffix}"),
                        task_id: &format!("named-task:{suffix}"),
                        request_key: &key,
                        specification: name.as_str(),
                        now: &now,
                        retain_until: &retain,
                    };
                    authority.create_bound_root(
                        &identity,
                        &grants,
                        creator.as_ref(),
                        issuer.as_ref(),
                        generations.as_ref(),
                        &request.into_payload_request(),
                        &options,
                    )?;
                    authority.recover_create_with_options(
                        &identity,
                        &grants,
                        creator.instance(),
                        &key,
                        name.as_str(),
                        &options,
                    )
                })
                .await;
                use super::create_recovery::RecoveredCreate;
                return Some(match result {
                    Ok(Ok(RecoveredCreate::Created {
                        session, address, ..
                    })) => CallToolResult::structured(
                        json!({"state":"created","session_ref":session,"address":address,"launchCwd":cwd}),
                    ),
                    Ok(Ok(RecoveredCreate::DefinitelyNotSent { .. })) => {
                        CallToolResult::structured_error(
                            json!({"code":"create_not_sent","effect":"none"}),
                        )
                    }
                    Ok(Err(GateError::IdempotencyConflict)) => CallToolResult::structured_error(
                        json!({"code":"idempotency_conflict","effect":"none"}),
                    ),
                    // The canonical gate was held by another operation. Nothing
                    // was created, so the same request stays safe to repeat.
                    Ok(Err(GateError::Busy)) => {
                        CallToolResult::structured_error(json!(Diagnostic::scope_busy()))
                    }
                    _ => CallToolResult::structured_error(json!(Diagnostic::create_unknown(Some(
                        receipt_ref
                    )))),
                });
            }
            let catalog::Request::Create(catalog::Create::Create {
                on_complete,
                sender,
                settings,
                instance_ref,
                project_ref,
                model,
                reasoning_effort,
                service_tier,
                prompt,
                attachments,
                request_key,
            }) = request
            else {
                return None;
            };
            let Caller::Principal(principal) = identity.caller() else {
                return Some(CallToolResult::structured_error(
                    json!({"code":"unauthorized","effect":"none"}),
                ));
            };
            let instance = self.creator.instance().clone();
            let target = match serde_json::to_string(&instance) {
                Ok(v) => v,
                Err(_) => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_instance","effect":"none"}),
                    ));
                }
            };
            if identity
                .authorize(
                    &self.grants,
                    &PrivateResource::Resource(format!("instance:{target}")),
                    Action::Write,
                )
                .is_err()
            {
                return Some(CallToolResult::structured_error(
                    json!({"code":"unauthorized","effect":"none"}),
                ));
            }
            if instance_ref != self.instance_ref {
                return Some(input_error(
                    "instance_mismatch",
                    "instance_ref",
                    "instance reference is not the configured target",
                    "the configured instance reference",
                    "Select the authorized instance reference from discovery and retry.",
                ));
            }
            let owner = self.owner.as_ref().filter(|(id, _)| id == &principal.id.0);
            if project_ref.is_some() && !matches!(owner, Some((_, false))) {
                return Some(input_error(
                    "project_unsupported",
                    "project_ref",
                    "project-scoped create is unsupported",
                    "omit project_ref for an isolated root",
                    "Omit project_ref and retry, or select an application that supports project-scoped creation.",
                ));
            }
            if project_ref.as_ref().is_some_and(|p| {
                !std::path::Path::new(p).is_absolute()
                    || p.len() > 4096
                    || p.chars().any(char::is_control)
                    || p.split('/').any(|s| s == "..")
            }) {
                return Some(input_error(
                    "invalid_cwd",
                    "project_ref",
                    "invalid working directory",
                    "absolute target directory",
                    "Use an absolute existing path without traversal.",
                ));
            }
            let flat = crate::domain::turn_settings::TurnSettings {
                model,
                reasoning_effort,
                service_tier,
            };
            let settings = settings.unwrap_or_default().overlay(&flat);
            let crate::domain::turn_settings::TurnSettings {
                model,
                reasoning_effort,
                service_tier,
            } = settings.clone();
            let settings = (settings != Default::default()).then_some(settings);
            if model.as_deref().is_some_and(|s| {
                owner.is_none()
                    || s.is_empty()
                    || s.len() > 128
                    || !s.as_bytes()[0].is_ascii_alphanumeric()
                    || !s
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            }) {
                return Some(input_error(
                    "invalid_model",
                    "model",
                    "invalid Codex model",
                    "protected route model",
                    "Select the model supported by the owner binding.",
                ));
            }
            if reasoning_effort.as_deref().is_some_and(|s| {
                owner.is_none()
                    || !matches!(
                        s,
                        "none" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
                    )
            }) {
                return Some(input_error(
                    "invalid_reasoning_effort",
                    "reasoningEffort",
                    "unsupported reasoning effort",
                    "Codex reasoning effort",
                    "Choose a supported effort for the Codex owner.",
                ));
            }
            if service_tier
                .as_deref()
                .is_some_and(|s| owner.is_none() || !matches!(s, "normal" | "fast"))
            {
                return Some(input_error(
                    "invalid_service_tier",
                    "serviceTier",
                    "unsupported service tier",
                    "normal or fast",
                    "Choose a supported tier for the Codex owner.",
                ));
            }
            let options = super::CodexCreateOptions {
                name: None,
                cwd: project_ref,
                model,
                reasoning_effort,
                service_tier,
            };
            if let Some(peer) = sender
                .as_ref()
                .filter(|peer| !crate::application::claude_web_parent::is_claude_web(peer))
                && !super::attribution::valid_parent(peer)
            {
                return Some(input_error(
                    "invalid_sender",
                    "sender",
                    "sender is not a usable parent address",
                    "host, harness and native session id of at most 128 characters each, 256 together, without control characters",
                    "Pass the parent's exact hostId, harness and nativeSessionId, or omit sender.",
                ));
            }
            let holder = format!(
                "mcp-create:{}",
                crate::application::fleet::browser_scope(&principal.id.0, &request_key)
            );
            let queued_position = match self.creator.admit_create(&options, &holder) {
                crate::application::model_admission::Admission::Proceed => None,
                crate::application::model_admission::Admission::Queued { position } => {
                    Some(position)
                }
                crate::application::model_admission::Admission::Unavailable { reason } => {
                    return Some(CallToolResult::structured_error(json!({
                        "code":"admission_unavailable",
                        "message":reason,
                        "effect":"none"
                    })));
                }
            };
            if queued_position.is_none()
                && let Some(result) = self.check_model(options.model.as_deref())
            {
                return Some(result);
            }
            let attachments = attachments.unwrap_or_default();
            if prompt.is_empty() && attachments.is_empty() {
                return Some(input_error(
                    "prompt_required",
                    "prompt",
                    "prompt is empty",
                    "prompt text or at least one attachment",
                    "Provide the intended prompt or an attachment and retry.",
                ));
            }
            if request_key.is_empty()
                || request_key.len() > 4096
                || request_key.chars().any(char::is_control)
            {
                return Some(input_error(
                    "request_key_invalid",
                    "request_key",
                    "request key is empty, too long, or contains control characters",
                    "a non-empty key of at most 4096 bytes without control characters",
                    "Provide a valid request key and retry.",
                ));
            }
            let bytes = match serde_json::to_vec(&(
                "mcp-create-v1",
                &principal.id.0,
                &instance,
                &request_key,
            )) {
                Ok(v) => v,
                Err(_) => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_request","effect":"none"}),
                    ));
                }
            };
            let suffix = Sha256::digest(bytes)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>();
            let intent = format!("mcp-create-intent:{suffix}");
            let task = format!("mcp-create-lineage:{suffix}");
            let receipt_ref = intent.clone();
            let child = match delivery_identifiers(&principal.id, &instance, &request_key) {
                Ok((_, _, v)) => v,
                Err(_) => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_request","effect":"none"}),
                    ));
                }
            };
            let now = match super::mcp_deliver::utc_now() {
                Ok(v) => v,
                Err(_) => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"clock_unavailable","effect":"none"}),
                    ));
                }
            };
            let authority = self.authority.clone();
            let grants = self.grants.clone();
            let creator = self.creator.clone();
            let issuer = self.issuer.clone();
            let generations = self.generations.clone();
            let reader = self.reader.clone();
            let delivery = self.delivery.clone();
            let policy = self.policy.clone();
            let retain = self.retain_until.clone();
            let identity = identity.clone();
            let job = if queued_position.is_some() {
                self.jobs.as_ref().and_then(|jobs| {
                    jobs.start_new("model-admission-create", holder.clone(), None)
                        .ok()
                        .map(|(job, _)| job)
                })
            } else {
                None
            };
            let job_id = job
                .as_ref()
                .map(|job| job.id.clone())
                .unwrap_or_else(|| holder.clone());
            let jobs = self.jobs.clone();
            let job_for_run = job.clone();
            let jobs_for_run = jobs.clone();
            let job_for_monitor = job.clone();
            let jobs_for_monitor = jobs.clone();
            let creator_for_run = creator.clone();
            let options_for_run = options.clone();
            let holder_for_run = holder.clone();
            let run =
                tokio::task::spawn_blocking(move || {
                    while queued_position.is_some() {
                        match creator_for_run.admit_create(&options_for_run, &holder_for_run) {
                            crate::application::model_admission::Admission::Proceed => break,
                            crate::application::model_admission::Admission::Queued { .. } => {
                                std::thread::sleep(std::time::Duration::from_millis(100));
                            }
                            crate::application::model_admission::Admission::Unavailable { .. } => {
                                std::thread::sleep(std::time::Duration::from_millis(100));
                            }
                        }
                    }
                    if let Some(job) = &job_for_run {
                        let _ = jobs_for_run.as_ref().and_then(|jobs| {
                            jobs.update(&job.id, |record| {
                                record.state = crate::application::automation_jobs::JobState::Running;
                                record.status_message = Some("model slot admitted".into());
                            }).ok()
                        });
                    }
                    let payload = SendPayload::new(&prompt, &attachments)
                        .map_err(GateError::InvalidAttachments)?
                        .with_settings(settings.as_ref());
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|_| GateError::Unavailable)?;
                    let outcome = runtime.block_on(create_with_options(
                        &authority,
                        &identity,
                        &grants,
                        creator.as_ref(),
                        issuer.as_ref(),
                        generations.as_ref(),
                        reader.as_ref(),
                        delivery.as_ref(),
                        policy.as_ref(),
                        CreateRequest {
                            intent_id: &intent,
                            task_id: &task,
                            request_key: &request_key,
                            specification: payload,
                            now: &now,
                            retain_until: &retain,
                        },
                        &options,
                        on_complete == Some(catalog::OnComplete::None),
                        // A claude.ai sender keeps its explicit enrollment; any
                        // other sender is the parent the scan will notify.
                        sender.as_ref().filter(|peer| {
                            !crate::application::claude_web_parent::is_claude_web(peer)
                        }),
                    ))?;
                    if on_complete != Some(catalog::OnComplete::None)
                        && let Some(sender) =
                            sender.filter(crate::application::claude_web_parent::is_claude_web)
                        && let super::create_prompt::CreatePromptOutcome::Admitted {
                            session,
                            receipt,
                        } = &outcome
                    {
                        let callback = crate::application::claude_web_parent::CloudCompletion {
                            sender,
                            turn_id: receipt.native_id.clone(),
                            name: None,
                        };
                        let _ = authority.callback_store(|mut writer| {
                            callback.enroll(&mut writer, session, &now)
                        });
                    }
                    let job_failure = if job_for_run.is_some() {
                        match &outcome {
                            super::create_prompt::CreatePromptOutcome::Admitted { receipt, .. } => {
                                runtime.block_on(wait_for_admitted_turn(reader.as_ref(), receipt))
                            }
                            _ => Some("native turn failed: outcome was not admitted".into()),
                        }
                    } else {
                        None
                    };
                    authority.record_create_task(
                        &identity, &grants, &instance, &child, &intent, payload, &options, outcome,
                    ).map(|result| {
                        if let Some(job) = &job_for_run {
                            let _ = jobs_for_run.as_ref().and_then(|jobs| {
                                jobs.update(&job.id, |record| {
                                    record.progress = 100;
                                    record.result = Some(json!({"task_ref": result}));
                                    if let Some(error) = job_failure {
                                        record.state = crate::application::automation_jobs::JobState::Failed;
                                        record.error = Some(error);
                                    } else {
                                        record.state = crate::application::automation_jobs::JobState::Completed;
                                    }
                                }).ok()
                            });
                        }
                        result
                    })
                })
                ;
            if let Some(position) = queued_position {
                tokio::spawn(async move {
                    if let Ok(Err(error)) = run.await
                        && let Some(job) = job_for_monitor
                    {
                        let _ = jobs_for_monitor.and_then(|jobs| {
                            jobs.update(&job.id, |record| {
                                record.state = crate::application::automation_jobs::JobState::Failed;
                                record.error = Some(format!("{error:?}"));
                            }).ok()
                        });
                    }
                });
                return Some(CallToolResult::structured(json!({
                    "state":"queued",
                    "jobId":job_id,
                    "position":position,
                    "effect":"pending"
                })));
            }
            let run = run.await;
            match run {
                Ok(Ok(id)) => Some(CallToolResult::structured(
                    json!({"_herder_create_task":id}),
                )),
                Ok(Err(GateError::InvalidAttachments(reason))) => {
                    Some(CallToolResult::structured_error(json!(
                        Diagnostic::invalid_attachments(reason)
                    )))
                }
                Ok(Err(GateError::SettingsUnsupported)) => Some(CallToolResult::structured_error(
                    json!({"code":"turn_settings_unsupported","effect":"none"}),
                )),
                Ok(Err(GateError::AttachmentsUnsupported)) => Some(
                    CallToolResult::structured_error(json!(Diagnostic::attachments_unsupported())),
                ),
                _ => Some(CallToolResult::structured_error(
                    serde_json::to_value(crate::error::Diagnostic::create_unknown(Some(
                        receipt_ref,
                    )))
                    .unwrap(),
                )),
            }
        })
    }
}
