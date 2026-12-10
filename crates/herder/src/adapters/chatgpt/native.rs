use std::{
    collections::HashSet,
    hash::{BuildHasher, RandomState},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout, timeout_at};

use super::{CdpError, ChatGptReadError, ChatGptReader, NormalizeError, NormalizedMessage};
use crate::adapters::browser::{
    BrowserActivity, BrowserAttachment, BrowserSubmitError, BrowserSubmitReason,
    MAX_ATTACHMENT_BYTES, RecoveryInput, validate_attachments,
};

const NATIVE: &str = include_str!("native.js");
const READ: &str = include_str!("read.js");
const COMPOSER: &str = include_str!("composer.js");
const NETWORK: &str = include_str!("network.js");
const CANCEL: &str = include_str!("cancel.js");
const DOWNLOAD: &str = include_str!("download.js");
const ORIGIN: &str = "https://chatgpt.com";

pub(super) fn regular_chat_url(href: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(href) else {
        return false;
    };
    url.origin().ascii_serialization() == ORIGIN
        && url.query().is_none()
        && url.fragment().is_none()
        && (url.path() == "/" || url.path().strip_prefix("/c/").is_some_and(native_id))
}

pub(super) fn native_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn check_id(id: &str) -> Result<(), ChatGptReadError> {
    native_id(id)
        .then_some(())
        .ok_or(ChatGptReadError::InvalidResponse)
}

impl ChatGptReader {
    async fn native(&mut self, op: &str, mut args: Value) -> Result<Value, ChatGptReadError> {
        let operation = match op {
            "list" | "read" | "activity" | "recovery" => READ,
            "cancel" => CANCEL,
            "download" => DOWNLOAD,
            _ => COMPOSER,
        };
        args["op"] = json!(op);
        args["scope"] = json!(&self.account_scope);
        if op == "fill" {
            args["cdpInput"] = json!(true);
        }
        if op == "click" && self.cdp.is_bezbrowser() {
            args["cdpClick"] = json!(true);
        }
        let observer = if op == "baseline" && args["firstSendProof"] == "network" {
            NETWORK
        } else {
            "null"
        };
        let expression =
            || format!("/* herder.chatgpt.{op} */\n({NATIVE})({operation},\n{args},({observer}))");
        let mut result = self
            .cdp
            .site(op, args.clone(), expression)
            .await
            .map_err(ChatGptReadError::Cdp)?;
        match result["origin"].as_str() {
            Some(ORIGIN) => {}
            Some(_) => return Err(ChatGptReadError::WrongOrigin),
            None => return Err(ChatGptReadError::InvalidResponse),
        }
        if result["error"] == "account" {
            return Err(ChatGptReadError::AccountMismatch);
        }
        match result["scope"].as_str() {
            Some(scope) if scope == self.account_scope => {}
            Some(_) => return Err(ChatGptReadError::AccountMismatch),
            None => return Err(ChatGptReadError::InvalidResponse),
        }
        if (result["error"] == "preflight"
            || (result["error"].is_null() && result["value"] == false))
            && let Some(reason) = result["reason"]
                .as_str()
                .and_then(BrowserSubmitReason::parse)
        {
            return Err(ChatGptReadError::Refused(reason));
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

    pub async fn read_conversation(
        &mut self,
        id: &str,
    ) -> Result<Vec<NormalizedMessage>, ChatGptReadError> {
        check_id(id)?;
        let mut value = self.native("read", json!({"id": id})).await?;
        if value["id"].as_str() != Some(id) {
            return Err(ChatGptReadError::Normalize(
                NormalizeError::ConversationMismatch,
            ));
        }
        serde_json::from_value(value["messages"].take())
            .map_err(|_| ChatGptReadError::InvalidResponse)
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
            conversation_id,
            text,
            attachments,
            recovery,
            request_key,
            None,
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
        arm_attempt: Option<&mut dyn FnMut(&[String], &str) -> Result<(), BrowserSubmitError>>,
    ) -> Result<(String, String), BrowserSubmitError> {
        use BrowserSubmitError::{BeforeSend, Unknown};
        if (text.trim().is_empty() && attachments.is_empty())
            || text.len() > 16_000
            || conversation_id.is_some_and(|id| !native_id(id))
            || (conversation_id.is_none() && !(self.fresh_blank && self.cdp.owns_target()))
            || (recovery.is_some() && (conversation_id.is_none() || !attachments.is_empty()))
        {
            return Err(BrowserSubmitError::refused("chatgpt_invalid_input"));
        }
        validate_attachments(attachments)
            .map_err(|_| BrowserSubmitError::refused("chatgpt_attachments_invalid"))?;
        self.verify_chat_mode()
            .await
            .map_err(|_| BrowserSubmitError::refused("chatgpt_route_unavailable"))?;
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
                return Err(BrowserSubmitError::refused("chatgpt_recovery_refused"));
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
        let mut args =
            json!({"id": conversation_id, "text": text, "ticket": ticket, "recovery": recovery});
        // The bezbrowser first-send strategy observes the site's own POST.
        // Other transports and attachments retain the inventory proof.
        if conversation_id.is_none() && attachments.is_empty() && self.cdp.is_bezbrowser() {
            args["firstSendProof"] = json!("network");
        }
        let value = self
            .native("baseline", args.clone())
            .await
            .map_err(|error| refusal(error, "baseline"))?;
        let before: Vec<String> = serde_json::from_value(value)
            .map_err(|_| BrowserSubmitError::refused("chatgpt_baseline_invalid"))?;
        if before.len() > 180
            || before.iter().any(|id| !native_id(id))
            || (conversation_id.is_none() && !before.is_empty())
        {
            return Err(BrowserSubmitError::refused("chatgpt_baseline_invalid"));
        }
        if let Some(arm_attempt) = arm_attempt {
            arm_attempt(&before, &ticket)?;
        }
        let mut fill = args.clone();
        if !attachments.is_empty() && self.cdp.is_bezbrowser() {
            let mut picker = args.clone();
            picker["attachments"] = json!(
                attachments
                    .iter()
                    .map(|file| json!({
                        "name": file.name,
                        "mime_type": file.mime_type,
                    }))
                    .collect::<Vec<_>>()
            );
            let selector = self
                .native("picker", picker)
                .await
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .ok_or(BeforeSend)?;
            self.cdp
                .upload_files(&selector, attachments)
                .await
                .map_err(|_| BeforeSend)?;
        } else {
            fill["attachments"] = json!(attachments);
        }
        match self.native("fill", fill).await {
            Ok(Value::Bool(true)) => {}
            Ok(Value::String(status)) if status == "unknown" => {
                self.fresh_blank = false;
                return Err(Unknown);
            }
            Err(ChatGptReadError::Cdp(CdpError::OutcomeUnknown { .. })) => return Err(Unknown),
            Err(error) => return Err(refusal(error, "fill")),
            _ => return Err(BrowserSubmitError::refused("chatgpt_fill_unavailable")),
        }
        let fresh = self.fresh_blank;
        self.fresh_blank = false;
        match self.native("click", args).await {
            Ok(Value::Bool(true)) => {}
            Ok(Value::Bool(false)) => {
                self.fresh_blank = fresh;
                return Err(BrowserSubmitError::refused("chatgpt_click_refused"));
            }
            Err(
                error @ (ChatGptReadError::Refused(_)
                | ChatGptReadError::WrongOrigin
                | ChatGptReadError::AccountMismatch),
            ) => {
                self.fresh_blank = fresh;
                return Err(refusal(error, "click"));
            }
            _ => return Err(Unknown),
        }
        // Every remaining operation is read-only, including after an
        // ambiguous acknowledgment. Never issue a second click.
        timeout(Duration::from_secs(30), async {
            let mut observed = conversation_id.map(str::to_owned);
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

fn refusal(error: ChatGptReadError, stage: &str) -> BrowserSubmitError {
    let cause = match error {
        ChatGptReadError::Refused(reason) => return BrowserSubmitError::BeforeSendReason(reason),
        ChatGptReadError::WrongOrigin => "origin_mismatch",
        ChatGptReadError::AccountMismatch => "account_mismatch",
        ChatGptReadError::ProviderStatus(status) => {
            let code = format!("chatgpt_{stage}_provider_{status}");
            return BrowserSubmitError::BeforeSendReason(
                BrowserSubmitReason::parse(&code).unwrap_or_else(|| {
                    BrowserSubmitReason::parse(&format!("chatgpt_{stage}_provider_other"))
                        .unwrap_or_default()
                }),
            );
        }
        _ => "unavailable",
    };
    BrowserSubmitError::refused(&format!("chatgpt_{stage}_{cause}"))
}

#[cfg(test)]
mod tests {
    use super::{COMPOSER, regular_chat_url};

    #[test]
    fn refusal_reason_preserves_provider_status_only_before_send() {
        use super::{ChatGptReadError, refusal};
        use crate::adapters::browser::BrowserSubmitError;
        let error = refusal(ChatGptReadError::ProviderStatus(429), "baseline");
        assert_eq!(
            error.reason().unwrap().as_str(),
            "chatgpt_baseline_provider_429"
        );
        assert_eq!(
            refusal(ChatGptReadError::ProviderStatus(599), "baseline")
                .reason()
                .unwrap()
                .as_str(),
            "chatgpt_baseline_provider_other",
        );
        assert_eq!(BrowserSubmitError::Unknown.reason(), None);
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
    fn uncertain_first_send_route_requires_a_new_complete_inventory_witness() {
        assert!(COMPOSER.contains("request.op === 'witness'"));
        assert!(COMPOSER.contains("witness.ticket !== request.ticket"));
        assert!(COMPOSER.contains("witness.complete"));
        assert!(COMPOSER.contains("witness.known.has(route)"));
        assert!(COMPOSER.contains("location.pathname !== '/c/' + route"));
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
