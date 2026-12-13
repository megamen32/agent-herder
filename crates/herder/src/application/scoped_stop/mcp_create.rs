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
    domain::adapter::{NativeSessionReader, SendPayload},
    error::Diagnostic,
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use serde_json::json;
use std::sync::Arc;

fn input_error(
    code: &'static str,
    field: &'static str,
    issue: &'static str,
    expected: &'static str,
    correction: &'static str,
) -> CallToolResult {
    let diagnostic = crate::error::Diagnostic {
        code,
        reason: None,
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
    owner: Option<(String, bool, &'static str)>,
    grants: Vec<Grant>,
    creator: Arc<C>,
    issuer: Arc<I>,
    generations: Arc<G>,
    reader: Arc<R>,
    delivery: Arc<D>,
    policy: Arc<P>,
    retain_until: String,
}

fn valid_owner_model(model: &str) -> bool {
    !model.is_empty()
        && model.len() <= 128
        && model.as_bytes()[0].is_ascii_alphanumeric()
        && model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:".contains(&b))
}

fn first_message_settings(
    settings: Option<crate::domain::turn_settings::TurnSettings>,
    opencode_owner: bool,
) -> Option<crate::domain::turn_settings::TurnSettings> {
    if !opencode_owner {
        return settings;
    }
    settings.and_then(|mut settings| {
        settings.model = None;
        (settings != Default::default()).then_some(settings)
    })
}
impl<C, I, G, R, D, P> ScopedCreateApplication<C, I, G, R, D, P> {
    pub fn with_named_cwd(mut self, cwd: Option<std::path::PathBuf>) -> Self {
        self.named_cwd = cwd;
        self
    }
    pub fn with_codex_owner(mut self, principal: String, restrict_cwd: bool) -> Self {
        self.owner = Some((principal, restrict_cwd, "codex"));
        self
    }
    pub fn with_opencode_owner(mut self, principal: String, restrict_cwd: bool) -> Self {
        self.owner = Some((principal, restrict_cwd, "opencode"));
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
            retain_until,
        })
    }
}
impl<C: BoundedFreshRootCreate, I, G, R, D, P> ScopedCreateApplication<C, I, G, R, D, P> {
    /// The instance catalog is the only list of models a create may name.
    fn check_model(creator: &C, model: Option<&str>) -> Option<CallToolResult> {
        let model = model?;
        let (code, issue, expected, correction) = match creator.model_in_catalog(model) {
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
                title,
                recover_only,
                cwd,
                model,
                reasoning_effort,
                service_tier,
            }) = &request
            {
                let recover_only = *recover_only;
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
                if !recover_only
                    && let Some(result) = Self::check_model(self.creator.as_ref(), model.as_deref())
                {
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
                    name: Some(title.clone().unwrap_or_else(|| name.clone())),
                    cwd: Some(cwd.clone()),
                    model: model.clone(),
                    reasoning_effort: reasoning_effort.clone(),
                    service_tier: service_tier.clone(),
                };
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
                    if !recover_only {
                        authority.create_bound_root(
                            &identity,
                            &grants,
                            creator.as_ref(),
                            issuer.as_ref(),
                            generations.as_ref(),
                            &request.into_payload_request(),
                            &options,
                        )?;
                    }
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
                    Ok(Ok(RecoveredCreate::Missing)) if recover_only => {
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
            let owner = self
                .owner
                .as_ref()
                .filter(|(id, _, _)| id == &principal.id.0);
            if project_ref.is_some() && !matches!(owner, Some((_, false, _))) {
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
                output_schema: None,
            };
            let settings = settings.unwrap_or_default().overlay(&flat);
            let crate::domain::turn_settings::TurnSettings {
                model,
                reasoning_effort,
                service_tier,
                output_schema: _,
            } = settings.clone();
            let settings = (settings != Default::default()).then_some(settings);
            let opencode_owner = matches!(owner, Some((_, _, "opencode")));
            let delivery_settings = first_message_settings(settings.clone(), opencode_owner);
            if model
                .as_deref()
                .is_some_and(|s| owner.is_none() || !valid_owner_model(s))
            {
                return Some(input_error(
                    "invalid_model",
                    "model",
                    "invalid model",
                    "protected route model",
                    "Select the model supported by the owner binding.",
                ));
            }
            let admission = crate::mcp::transport::QUEUED_CREATE
                .try_with(Clone::clone)
                .ok();
            if admission.is_none()
                && let Some(result) = Self::check_model(self.creator.as_ref(), model.as_deref())
            {
                return Some(result);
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
            let suffix = match super::create_recovery::mcp_create_suffix(
                &principal.id,
                &instance,
                &request_key,
            ) {
                Ok(v) => v,
                Err(_) => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_request","effect":"none"}),
                    ));
                }
            };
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
            let authority = Arc::new(
                (*self.authority).clone().with_caller_session(
                    identity
                        .caller_session()
                        .cloned()
                        .or_else(|| self.authority.caller_session().cloned()),
                ),
            );
            let grants = self.grants.clone();
            let creator = self.creator.clone();
            let issuer = self.issuer.clone();
            let generations = self.generations.clone();
            let reader = self.reader.clone();
            let delivery = self.delivery.clone();
            let policy = self.policy.clone();
            let retain = self.retain_until.clone();
            let identity = identity.clone();
            let principal_id = principal.id.clone();
            use super::create_prompt::CreatePromptOutcome;
            let pending = if let Some(admission) = admission {
                let payload = match SendPayload::new(&prompt, &attachments) {
                    Ok(payload) => payload.with_settings(delivery_settings.as_ref()),
                    Err(reason) => {
                        return Some(CallToolResult::structured_error(json!(
                            Diagnostic::invalid_attachments(reason)
                        )));
                    }
                };
                let reservation = admission.reserve(
                    intent.clone(),
                    options.payload_hash(&instance, payload),
                    || {
                        authority.record_create_task(
                            &identity,
                            &grants,
                            &instance,
                            &child,
                            &intent,
                            &request_key,
                            payload,
                            &options,
                            CreatePromptOutcome::CreateQueued,
                        )
                    },
                );
                match reservation {
                    Ok((task, Some(reservation))) => Some((admission, task, reservation)),
                    Ok((task, None)) => {
                        return Some(CallToolResult::structured(
                            json!({"_herder_create_task":task,"state":"queued"}),
                        ));
                    }
                    Err(code) => {
                        return Some(CallToolResult::structured_error(
                            json!({"code":code,"effect":"none"}),
                        ));
                    }
                }
            } else {
                None
            };
            let queued = pending.is_some();
            let execute = move || {
                let payload = SendPayload::new(&prompt, &attachments)
                    .map_err(GateError::InvalidAttachments)?
                    .with_settings(delivery_settings.as_ref());
                let record = |outcome: CreatePromptOutcome| loop {
                    let result = authority.record_create_task(
                        &identity,
                        &grants,
                        &instance,
                        &child,
                        &intent,
                        &request_key,
                        payload,
                        &options,
                        outcome.clone(),
                    );
                    if queued && matches!(result, Err(GateError::Busy)) {
                        std::thread::sleep(std::time::Duration::from_millis(25));
                    } else {
                        break result;
                    }
                };
                let now = match super::mcp_deliver::utc_now() {
                    Ok(now) => now,
                    Err(_) if queued => {
                        return record(CreatePromptOutcome::CreateQueueFailed {
                            code: "clock_unavailable",
                            effect: "none",
                            reason: None,
                        });
                    }
                    Err(_) => return Err(GateError::Unavailable),
                };
                if queued
                    && matches!(
                        authority.recover_create_with_options(
                            &identity,
                            &grants,
                            &instance,
                            &request_key,
                            payload,
                            &options,
                        ),
                        Ok(super::create_recovery::RecoveredCreate::Missing)
                    )
                    && let Some(error) =
                        Self::check_model(creator.as_ref(), options.model.as_deref())
                {
                    let code = if error
                        .structured_content
                        .as_ref()
                        .is_some_and(|body| body["code"] == "unsupported_model")
                    {
                        "unsupported_model"
                    } else {
                        "model_catalog_unavailable"
                    };
                    return record(CreatePromptOutcome::CreateQueueFailed {
                        code,
                        effect: "none",
                        reason: None,
                    });
                }
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|_| GateError::Unavailable)?;
                let outcome = match runtime.block_on(create_with_options(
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
                    sender
                        .as_ref()
                        .filter(|peer| !crate::application::claude_web_parent::is_claude_web(peer)),
                )) {
                    Ok(outcome) => outcome,
                    Err(error) if queued => {
                        let (code, effect, reason) = match error {
                            GateError::InvalidAttachments(reason) => {
                                ("invalid_attachments", "none", Some(reason))
                            }
                            GateError::SettingsUnsupported => (
                                "turn_settings_unsupported",
                                "none",
                                Some("turn_settings_unsupported"),
                            ),
                            GateError::AttachmentsUnsupported(reason) => {
                                ("attachments_unsupported", "none", Some(reason))
                            }
                            _ => ("create_outcome_unknown", "unknown", None),
                        };
                        return record(CreatePromptOutcome::CreateQueueFailed {
                            code,
                            effect,
                            reason,
                        });
                    }
                    Err(error) => return Err(error),
                };
                if let super::create_prompt::CreatePromptOutcome::Admitted {
                    session,
                    receipt,
                    recovered,
                } = &outcome
                {
                    let callback_sender = if *recovered {
                        authority
                            .read_attribution(&identity, &principal_id, &session.0)
                            .ok()
                            .flatten()
                            .filter(|record| !record.callback_disabled)
                            .and_then(|record| record.parent_session)
                    } else if on_complete != Some(catalog::OnComplete::None) {
                        sender.clone()
                    } else {
                        None
                    };
                    if let Some(sender) =
                        callback_sender.filter(crate::application::claude_web_parent::is_claude_web)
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
                }
                record(outcome)
            };
            if let Some((admission, task, reservation)) = pending {
                tokio::spawn(async move {
                    let active = admission.acquire().await;
                    let _ = tokio::task::spawn_blocking(move || {
                        let _reservation = reservation;
                        let result = execute();
                        active.set_reason(if result.is_ok() {
                            "receipt_recorded"
                        } else {
                            "receipt_error"
                        });
                        result
                    })
                    .await;
                });
                return Some(CallToolResult::structured(
                    json!({"_herder_create_task":task,"state":"queued"}),
                ));
            }
            let run = tokio::task::spawn_blocking(execute).await;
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
                Ok(Err(GateError::AttachmentsUnsupported(reason))) => {
                    Some(CallToolResult::structured_error(json!(
                        Diagnostic::attachments_unsupported(reason)
                    )))
                }
                Ok(Err(GateError::IdempotencyConflict)) => Some(CallToolResult::structured_error(
                    json!({"code":"idempotency_conflict","effect":"none","retry":"forbidden"}),
                )),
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

#[cfg(test)]
mod model_id_tests {
    use super::{first_message_settings, valid_owner_model};
    use crate::domain::turn_settings::TurnSettings;

    #[test]
    fn provider_qualified_model_ids_are_valid() {
        assert!(valid_owner_model("opencodex/gpt-5.6-sol"));
        assert!(valid_owner_model(
            "opencodex/omniroute/opencode/glm-5.3-flash-free"
        ));
        assert!(valid_owner_model("openai:gpt-5.6-sol"));
        assert!(!valid_owner_model("/gpt-5.6-sol"));
        assert!(!valid_owner_model("openai/gpt 5.6"));
    }

    #[test]
    fn opencode_model_is_a_create_option_not_a_first_message_setting() {
        let settings = TurnSettings {
            model: Some("opencodex/gpt-5.6-sol".into()),
            ..Default::default()
        };
        assert_eq!(first_message_settings(Some(settings.clone()), true), None);
        assert_eq!(
            first_message_settings(Some(settings.clone()), false),
            Some(settings)
        );
    }
}
