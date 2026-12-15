mod rendered; mod foreign_draft;
use std::{collections::HashSet, hash::{BuildHasher, RandomState}, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::time::{Instant, sleep, timeout, timeout_at};

use super::{CdpError, ChatGptReadError, ChatGptReader, NormalizeError};
use crate::adapters::browser::{
    BrowserActivity, BrowserAttachment, BrowserSubmitError, MAX_ATTACHMENT_BYTES, RecoveryInput,
    validate_attachments,
};

const NATIVE: &str = include_str!("native.js");
const READ: &str = include_str!("read.js");
const COMPOSER: &str = concat!(
    "(() => {\n",
    include_str!("model-picker.js"),
    include_str!("composer.js"),
    "\nreturn useChatGptComposer;\n})()"
);
const CANCEL: &str = include_str!("cancel.js");
const DOWNLOAD: &str = include_str!("download.js"); const HANDOFF: &str = concat!("(() => {\n", include_str!("handoff.js"), "\nreturn chatGptHandoff;\n})()");
const ORIGIN: &str = "https://chatgpt.com";

pub(super) use super::read_error::{check_id, native_id, regular_chat_url};
use super::read_error::{baseline_error, upload_refusal_is_before_send};

fn upload_descriptors(files: &[BrowserAttachment]) -> Result<Value, BrowserSubmitError> {
    files
        .iter()
        .map(|file| {
            let bytes = STANDARD
                .decode(&file.data_base64)
                .map_err(|_| BrowserSubmitError::BeforeSend)?;
            let digest: String = Sha256::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            Ok(json!({
                "name": file.name,
                "mime_type": file.mime_type,
                "size": bytes.len(),
                "sha256": digest,
            }))
        })
        .collect::<Result<Vec<_>, _>>()
        .map(Value::Array)
}

impl ChatGptReader {
    pub(super) async fn native(&mut self, op: &str, mut args: Value) -> Result<Value, ChatGptReadError> {
        let operation = match op {
            "list" | "read" | "activity" | "recovery" => READ,
            "cancel" => CANCEL,
            "foreignDraft" => foreign_draft::OPERATION,
            "download" => DOWNLOAD, "handoff" | "clickHandoff" => HANDOFF,
            _ => COMPOSER,
        };
        rendered::prepare(&mut args, op, &self.account_scope, self.cdp.is_bezbrowser());
        let gate = match rendered::admit(self, &mut args).await? {
            rendered::Admission::Native(file) => file,
            rendered::Admission::Return(value) => return Ok(value),
        };
        let expression = || format!("/* herder.chatgpt.{op} */\n({NATIVE})({operation},\n{args})");
        let mut result = self
            .cdp
            .site(op, args.clone(), expression)
            .await
            .map_err(ChatGptReadError::Cdp)?;
        rendered::validate(&result, &self.account_scope)?;
        if result["error"] == "cache_miss" && args["cachePolicy"]["mounted"] == true {
            return rendered::display_turn(self, &args).await;
        }
        if result["warning"] == "chatgpt_baseline_unavailable" {
            eprintln!("warning: chatgpt_baseline_unavailable; first send using text and time receipt");
            if result["status"] == 429 && let Some(file) = gate {
                if super::throttle::block(file, result["retryAfter"].as_str()).is_err() { eprintln!("warning: could not persist ChatGPT cooldown"); }
            }
        } else if result["error"].is_null() && result["network"] == true && let Some(file) = gate {
            super::throttle::success(file).map_err(|_| ChatGptReadError::InvalidResponse)?;
        } else if result["error"] == "provider" && result["status"] == 429 {
            if let Some(value) = rendered::blocked(gate, &args, &result)? {
                return Ok(value);
            }
        }
        match result["error"].as_str() {
            None => result
                .get_mut("value")
                .map(Value::take)
                .ok_or(ChatGptReadError::InvalidResponse),
            Some("provider") => Err(ChatGptReadError::ProviderStatus(
                result["status"]
                    .as_u64()
                    .and_then(|s| u16::try_from(s).ok())
                    .ok_or(ChatGptReadError::InvalidResponse)?,
            )),
            Some("identity") => Err(ChatGptReadError::Normalize(
                NormalizeError::ConversationMismatch,
            )),
            Some("mapping") => Err(ChatGptReadError::Normalize(NormalizeError::MissingMapping)),
            Some("missing") => Err(ChatGptReadError::ProviderStatus(404)),
            Some("context_too_large") => {
                Err(ChatGptReadError::Normalize(NormalizeError::ContextTooLarge))
            }
            Some("origin") => Err(ChatGptReadError::WrongOrigin),
            Some("preflight") if op == "baseline" => Err(ChatGptReadError::ComposerPreflight(
                crate::adapters::browser::Refusal::composer(result["blocker"].as_str()),
            )),
            Some(_) => Err(ChatGptReadError::InvalidResponse),
        }
    }

    pub async fn list_native_ids(&mut self, limit: usize) -> Result<Vec<String>, ChatGptReadError> {
        let limit = limit.min(1000);
        let value = self.native("list", json!({"limit": limit})).await?;
        let ids: Vec<String> =
            serde_json::from_value(value).map_err(|_| ChatGptReadError::InvalidResponse)?;
        let mut seen = HashSet::new();
        if ids.len() > limit || ids.iter().any(|id| !native_id(id) || !seen.insert(id)) {
            return Err(ChatGptReadError::InvalidResponse);
        }
        Ok(ids)
    }

    pub async fn session_activity(
        &mut self,
        id: &str,
    ) -> Result<BrowserActivity, ChatGptReadError> {
        check_id(id)?;
        let value = self.native("activity", json!({"id": id})).await?;
        if value["id"].as_str() != Some(id) {
            return Err(ChatGptReadError::Normalize(
                NormalizeError::ConversationMismatch,
            ));
        }
        match value["activity"].as_str() {
            Some("idle") => Ok(BrowserActivity::Idle),
            Some("busy") => Ok(BrowserActivity::Busy),
            Some("unknown") => Ok(BrowserActivity::Unknown),
            _ => Err(ChatGptReadError::InvalidResponse),
        }
    }

    /// Return an exact, positively failed assistant node and its native user
    /// parent on the current conversation branch. Absence is not inferred.
    pub async fn recovery_boundary(&mut self, id: &str) -> Result<Option<Value>, ChatGptReadError> {
        check_id(id)?;
        let value = self.native("recovery", json!({"id": id})).await?;
        if value.is_null() {
            return Ok(None);
        }
        if value["id"].as_str() != Some(id)
            || value["status"].as_str() != Some("failed")
            || value["turnId"].as_str().is_none_or(|s| !native_id(s))
            || value["inputItemId"].as_str().is_none_or(|s| !native_id(s))
        {
            return Err(ChatGptReadError::InvalidResponse);
        }
        Ok(Some(value))
    }

    pub async fn cancel_turn(
        &mut self,
        remote: &str,
        input_message_id: &str,
    ) -> Result<bool, ChatGptReadError> {
        check_id(remote)?;
        check_id(input_message_id)?;
        let value = self
            .native(
                "cancel",
                json!({"id": remote, "inputMessageId": input_message_id}),
            )
            .await?;
        if value["id"].as_str() != Some(remote)
            || value["inputMessageId"].as_str() != Some(input_message_id)
        {
            return Err(ChatGptReadError::InvalidResponse);
        }
        value["stopped"]
            .as_bool()
            .ok_or(ChatGptReadError::InvalidResponse)
    }

    pub(crate) async fn recovery_receipt(
        &mut self,
        id: &str,
        key: &str,
    ) -> Result<Option<String>, ChatGptReadError> {
        check_id(id)?;
        if !self.cdp.is_extension() {
            return Ok(None);
        }
        let params = json!({"scope": self.account_scope, "id": id, "requestKey": key});
        let value = self
            .cdp
            .site("recovery-receipt", params, String::new)
            .await
            .map_err(ChatGptReadError::Cdp)?;
        match value {
            Value::Null => Ok(None),
            Value::String(id) if native_id(&id) => Ok(Some(id)),
            _ => Err(ChatGptReadError::InvalidResponse),
        }
    }

    /// Clears the shared home draft only when it is exactly `text`.
    pub(crate) async fn clear_home_draft(&mut self, text: &str) -> Result<bool, ChatGptReadError> {
        let value = self
            .native("clearDraft", json!({"id": Value::Null, "text": text}))
            .await?;
        Ok(value == Value::Bool(true))
    }

    pub(crate) async fn first_send_route(
        &mut self,
        ticket: &str,
        deadline: Instant,
    ) -> Result<Option<String>, ChatGptReadError> {
        if Instant::now() >= deadline {
            return Ok(None);
        }
        timeout_at(deadline, async {
            for attempt in 0..30 {
                if attempt != 0 {
                    sleep(Duration::from_millis(200 * attempt)).await;
                }
                let value = self
                    .native("witness", json!({"id": Value::Null, "ticket": ticket}))
                    .await?;
                match value {
                    Value::Null => {}
                    Value::Object(object) => {
                        return object
                            .get("route")
                            .and_then(Value::as_str)
                            .filter(|id| native_id(id))
                            .map(str::to_owned)
                            .map(Some)
                            .ok_or(ChatGptReadError::InvalidResponse);
                    }
                    _ => return Err(ChatGptReadError::InvalidResponse),
                }
            }
            Ok(None)
        })
        .await
        .unwrap_or(Ok(None))
    }

    pub async fn read_attachment(
        &mut self,
        remote: &str,
        message_id: &str,
        attachment_id: &str,
    ) -> Result<BrowserAttachment, ChatGptReadError> {
        check_id(remote)?;
        check_id(message_id)?;
        check_id(attachment_id)?;
        let mut value = self.native("download", json!({
            "id": remote, "messageId": message_id, "attachmentId": attachment_id, "maxBytes": MAX_ATTACHMENT_BYTES
        })).await?;
        if value["id"].as_str() != Some(remote)
            || value["messageId"].as_str() != Some(message_id)
            || value["attachmentId"].as_str() != Some(attachment_id)
        {
            return Err(ChatGptReadError::InvalidResponse);
        }
        let file: BrowserAttachment = serde_json::from_value(value["attachment"].take())
            .map_err(|_| ChatGptReadError::InvalidResponse)?;
        file.validate()
            .map_err(|_| ChatGptReadError::InvalidResponse)?;
        Ok(file)
    }

    /// The initial blank target can be navigated once. An attached page
    /// (including an attached blank page) can never be repurposed.
    pub async fn open_conversation(&mut self, id: &str) -> Result<(), ChatGptReadError> {
        check_id(id)?;
        if !self.fresh_blank || !self.cdp.owns_target() {
            return Err(ChatGptReadError::InvalidResponse);
        }
        self.fresh_blank = false;
        match self.native("open", json!({"id": id})).await {
            Ok(Value::Bool(true)) | Err(ChatGptReadError::Cdp(CdpError::Protocol)) => {}
            Ok(_) => return Err(ChatGptReadError::InvalidResponse),
            Err(error) => return Err(error),
        }
        // location.assign can destroy the old evaluation context before
        // Chrome acknowledges it. Only observe the resulting navigation.
        let url = format!("{ORIGIN}/c/{id}");
        timeout(Duration::from_secs(8), async {
            loop {
                match self.cdp.href().await {
                    Ok(value) if value.as_str() == Some(&url) => break,
                    Ok(value)
                        if matches!(
                            value.as_str(),
                            Some("about:blank" | "https://chatgpt.com/")
                        ) => {}
                    Err(CdpError::Protocol) => {}
                    Err(error) => return Err(ChatGptReadError::Cdp(error)),
                    Ok(_) => return Err(ChatGptReadError::InvalidResponse),
                }
                sleep(Duration::from_millis(100)).await;
            }
            if self.native("opened", json!({"id": id})).await? != true {
                return Err(ChatGptReadError::InvalidResponse);
            }
            Ok(())
        })
        .await
        .map_err(|_| ChatGptReadError::InvalidResponse)?
    }

    pub async fn submit_message(
        &mut self,
        conversation_id: Option<&str>,
        text: &str,
    ) -> Result<(String, String), BrowserSubmitError> {
        self.submit_with_attachments(conversation_id, text, &[])
            .await
    }

    pub async fn submit_with_attachments(
        &mut self,
        conversation_id: Option<&str>,
        text: &str,
        attachments: &[BrowserAttachment],
    ) -> Result<(String, String), BrowserSubmitError> {
        self.submit_guarded(conversation_id, text, attachments, None, None)
            .await
    }

    pub(crate) async fn submit_guarded(
        &mut self,
        conversation_id: Option<&str>,
        text: &str,
        attachments: &[BrowserAttachment],
        recovery: Option<&RecoveryInput>,
        request_key: Option<&str>,
    ) -> Result<(String, String), BrowserSubmitError> {
        self.submit_guarded_with_attempt(
            conversation_id, text, attachments, recovery, request_key, None, None,
        )
        .await
    }

    pub(crate) async fn submit_guarded_with_attempt(
        &mut self,
        conversation_id: Option<&str>,
        text: &str,
        attachments: &[BrowserAttachment],
        recovery: Option<&RecoveryInput>,
        request_key: Option<&str>,
        prior_homes: Option<(Vec<String>, i64)>,
        arm_attempt: Option<&mut dyn FnMut(&[String], &str) -> Result<(), BrowserSubmitError>>,
    ) -> Result<(String, String), BrowserSubmitError> {
        use BrowserSubmitError::{BeforeSend, Refused, Unknown};
        use crate::adapters::browser::Refusal;
        if (text.trim().is_empty() && attachments.is_empty())
            || text.len() > 16_000
            || conversation_id.is_some_and(|id| !native_id(id))
            || (conversation_id.is_none() && !(self.fresh_blank && self.cdp.owns_target()))
            || (recovery.is_some() && (conversation_id.is_none() || !attachments.is_empty()))
        {
            return Err(BeforeSend);
        }
        validate_attachments(attachments).map_err(|_| BeforeSend)?;
        self.verify_chat_mode().await.map_err(|_| BeforeSend)?;
        if let Some(recovery) = recovery
            && self.cdp.is_extension()
        {
            let id = conversation_id.ok_or(BeforeSend)?;
            let request_key = request_key.ok_or(BeforeSend)?;
            let args = json!({ "scope": self.account_scope, "id": id, "text": text,
                "recovery": recovery, "requestKey": request_key });
            let response = self
                .cdp
                .site("recover", args, String::new)
                .await
                .map_err(|_| Unknown)?;
            if response["status"] == "not_sent" {
                return Err(BeforeSend);
            }
            if response["status"] != "sent" || response["id"].as_str() != Some(id) {
                return Err(Unknown);
            }
            let message = response["messageId"]
                .as_str()
                .filter(|id| native_id(id))
                .ok_or(Unknown)?;
            return Ok((id.into(), message.into()));
        }
        // Independent readers can share a Chrome target. Bind all stages to
        // this invocation, including two submissions with identical content.
        let ticket = RandomState::new().hash_one(()).to_string();
        let args =
            json!({"id": conversation_id, "text": text, "ticket": ticket, "recovery": recovery});
        let mut baseline = args.clone();
        baseline["model"] = json!(target_model(
            self.model.as_deref(),
            std::env::var("AGENT_HERDER_CHATGPT_MODEL").ok().as_deref(),
        ));
        if conversation_id.is_none() && let Some((priors, until)) = prior_homes {
            baseline["priorHomes"] = json!(priors); baseline["clearBefore"] = until.into();
        }
        let value = self
            .native("baseline", baseline)
            .await
            .map_err(baseline_error)?;
        let before: Vec<String> = serde_json::from_value(value).map_err(|_| Refused(Refusal::Baseline))?;
        if before.len() > 180
            || before.iter().any(|id| !native_id(id))
            || (conversation_id.is_none() && !before.is_empty())
        {
            return Err(BeforeSend);
        }
        if let Some(arm_attempt) = arm_attempt {
            arm_attempt(&before, &ticket)?;
        }
        let mut fill = args.clone();
        if !attachments.is_empty() && self.cdp.is_bezbrowser() {
            let mut picker = args.clone();
            picker["attachments"] = upload_descriptors(attachments)?;
            let selector = match self.native("picker", picker).await {
                Ok(Value::String(status)) if status == "unknown" => {
                    self.fresh_blank = false;
                    return Err(Unknown);
                }
                Ok(Value::String(selector)) => selector,
                Err(ChatGptReadError::Cdp(CdpError::OutcomeUnknown { .. })) => {
                    self.fresh_blank = false;
                    return Err(Unknown);
                }
                _ => return Err(BeforeSend),
            };
            match self.cdp.upload_files(&selector, attachments).await {
                Ok(()) => {}
                Err(CdpError::OutcomeUnknown { .. }) => {
                    self.fresh_blank = false;
                    return Err(Unknown);
                }
                Err(_) => {
                    let mut release = args.clone();
                    release["definiteFailure"] = json!(true);
                    let result = self.native("releaseUpload", release).await.ok();
                    if upload_refusal_is_before_send(result.as_ref()) {
                        return Err(BeforeSend);
                    }
                    self.fresh_blank = false;
                    return Err(Unknown);
                }
            }
            fill["cdpUploadGuard"] = json!(true);
        } else {
            fill["attachments"] = json!(attachments);
        }
        match self.native("fill", fill).await {
            Ok(Value::Bool(true)) => {}
            Ok(Value::String(status)) if status == "unknown" => {
                self.fresh_blank = false;
                return Err(Unknown);
            }
            Err(ChatGptReadError::Cdp(CdpError::OutcomeUnknown { .. })) => {
                self.fresh_blank = false;
                return Err(Unknown);
            }
            _ => return Err(Refused(Refusal::Fill)),
        }
        let fresh = self.fresh_blank;
        self.fresh_blank = false;
        match self.native("click", args).await {
            Ok(Value::Bool(true)) => {}
            Ok(Value::Bool(false))
            | Err(ChatGptReadError::WrongOrigin | ChatGptReadError::AccountMismatch) => {
                self.fresh_blank = fresh;
                return Err(Refused(Refusal::Click));
            }
            _ => return Err(Unknown),
        }
        // Every remaining operation is read-only, including after an
        // ambiguous acknowledgment. Never issue a second click.
        self.confirm_submission(conversation_id, conversation_id, &ticket, text, &before).await
    }

    pub(crate) async fn confirm_submission(
        &mut self, conversation_id: Option<&str>, candidate: Option<&str>, ticket: &str,
        text: &str, before: &[String],
    ) -> Result<(String, String), BrowserSubmitError> {
        use BrowserSubmitError::Unknown;
        timeout(Duration::from_secs(30), async {
            let mut observed = candidate.map(str::to_owned);
            for attempt in 0..20 {
                if attempt != 0 {
                    sleep(Duration::from_millis(200 * attempt)).await;
                }
                let value = self.native("receipt", json!({
                    "id": conversation_id, "observedId": observed, "before": before, "text": text, "ticket": ticket,
                })).await.map_err(|_| Unknown)?;
                match value.get("id") {
                    Some(Value::String(id))
                        if native_id(id) && observed.as_ref().is_none_or(|old| old == id) =>
                    {
                        observed = Some(id.clone());
                    }
                    Some(Value::Null) if observed.is_none() => {}
                    _ => return Err(Unknown),
                }
                match value.get("messageId") {
                    Some(Value::String(id)) if native_id(id) && !before.contains(id) => {
                        return Ok((observed.ok_or(Unknown)?, id.clone()));
                    }
                    Some(Value::Null) => {}
                    _ => return Err(Unknown),
                }
            }
            Err(Unknown)
        })
        .await
        .unwrap_or(Err(Unknown))
    }
}

/// Free and unlimited; chats that herder creates should not spend paid limits.
const DEFAULT_MODEL: &str = "6.2 Sol Instant";

/// The model label the composer selects before a send. A per-request model wins;
/// otherwise the owner setting `AGENT_HERDER_CHATGPT_MODEL`; otherwise the free
/// Instant model. Empty or `current` keeps the page choice.
fn target_model(request: Option<&str>, owner: Option<&str>) -> Option<String> {
    let pick = request.map(str::trim).filter(|m| !m.is_empty())
        .or_else(|| owner.map(str::trim))
        .unwrap_or(DEFAULT_MODEL);
    (!pick.is_empty() && !pick.eq_ignore_ascii_case("current")).then(|| pick.to_owned())
}

#[test]
fn target_model_prefers_request_then_owner_then_instant() {
    for (request, owner, expected) in [
        (None, None, Some(DEFAULT_MODEL)),
        (Some("6.3 Astra"), None, Some("6.3 Astra")),
        (Some("  "), Some("Thinking"), Some("Thinking")),
        (Some("Pro"), Some("Thinking"), Some("Pro")),
        (None, Some(""), None),
        (None, Some("current"), None),
        (Some("current"), Some("Instant"), None),
    ] {
        assert_eq!(target_model(request, owner).as_deref(), expected, "{request:?} {owner:?}");
    }
}

#[cfg(test)]
mod tests {
    use super::{COMPOSER, regular_chat_url, upload_descriptors, upload_refusal_is_before_send};
    use base64::{Engine, engine::general_purpose::STANDARD};
    use serde_json::json;

    #[test]
    fn upload_refusal_classification_table() {
        for (name, release, before_send) in [
            ("released", Some(json!(true)), true),
            ("reservation retained", Some(json!(false)), true),
            ("outside send", Some(json!("unknown")), false),
            ("missing response", None, false),
            ("null response", Some(json!(null)), false),
            (
                "malformed response",
                Some(json!({ "released": true })),
                false,
            ),
            ("truthy string", Some(json!("true")), false),
        ] {
            assert_eq!(
                upload_refusal_is_before_send(release.as_ref()),
                before_send,
                "{name}"
            );
        }
    }

    #[test]
    fn upload_descriptors_bind_ten_kib_bytes_and_metadata_without_inline_body() {
        let bytes: Vec<u8> = (0..10 * 1024).map(|i| (i % 256) as u8).collect();
        let mut file = crate::domain::attachment::InlineAttachment {
            name: "proof-10k.txt".into(),
            mime_type: "text/plain".into(),
            data_base64: STANDARD.encode(&bytes),
        };
        assert_eq!(
            upload_descriptors(std::slice::from_ref(&file)).unwrap(),
            json!([{
                "name": "proof-10k.txt", "mime_type": "text/plain", "size": 10240,
                "sha256": "e96760a87768717bcebcfd25ddc7d46b4dbc95a4b0014def080c08539f7d90d0",
            }])
        );
        file.data_base64 = "invalid-base64".into();
        assert!(upload_descriptors(&[file]).is_err());
    }

    #[test]
    fn regular_chat_mode_accepts_root_and_chat_routes_only() {
        assert!(regular_chat_url("https://chatgpt.com/"));
        assert!(regular_chat_url(
            "https://chatgpt.com/c/11111111-1111-4111-8111-111111111111"
        ));
        assert!(!regular_chat_url("https://chatgpt.com/work"));
        assert!(!regular_chat_url("https://chatgpt.com/c/chat?mode=work"));
        assert!(!regular_chat_url("https://example.com/"));
    }

    #[test]
    fn navigation_witness_lives_through_receipt_and_is_aborted_afterwards() {
        assert!(COMPOSER.contains("witness.navigation"));
        assert!(COMPOSER.contains("navigation?.abort"));
        assert!(COMPOSER.contains("cdpInserted"));
        assert!(COMPOSER.contains("button.click()"));
        assert!(!COMPOSER.contains("AbortSignal.timeout(15000)"));
    }

    #[test]
    fn first_send_route_waits_for_late_provider_navigation() {
        let source = include_str!("native.rs");
        let function = source
            .split("pub(crate) async fn first_send_route")
            .nth(1)
            .and_then(|tail| tail.split("pub async fn read_attachment").next())
            .expect("first_send_route source");
        assert!(function.contains("for attempt in 0..30"));
        assert!(function.contains("sleep(Duration::from_millis(200 * attempt)).await"));
    }
}
