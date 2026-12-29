//! ChatGPT operations on one account and Chrome target, and offline transcript projection.

pub mod answer_events; #[cfg(test)] mod read_overlay_test; pub mod answer_ready; pub mod dots; pub mod dot_tasks; pub mod network_events;
pub mod answer_ready_edge; pub mod unfinished; pub mod autopilot_commands; pub mod autopilot_loop; pub mod autopilot_review; pub mod prompt_fit; pub mod autopilot_turn;
mod dom_selectors; mod fresh_prompts; pub(crate) mod extensions; mod handoff; mod merged_answer; mod native; mod old_copy; pub(crate) use old_copy::BROKE_OFF; mod open_again; pub(crate) mod reload; pub(crate) use native::diag_emit; pub mod passive; pub(crate) mod text_run; pub use handoff::{Handoff, HandoffClick, MAX_KEY, classify, printable};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::time::Duration;

use super::browser::{BrowserAttachment, BrowserFile, page::PageConnection};
use super::cdp::{
    CdpConnection, CdpCreateError, CdpError, CdpTargetIdentity, create_page_target_with_origin_port,
};

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NormalizeError {
    MissingConversationId,
    ConversationMismatch,
    MissingMapping,
    ContextTooLarge,
}

mod message; pub use message::NormalizedMessage; mod read_error; pub(crate) mod reply_text; mod throttle; mod turn_calls; pub(crate) use throttle::cooldown_remaining; #[cfg(not(test))] pub(crate) use throttle::shared_root as shared_runtime_dir;
pub use read_error::ChatGptReadError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatGptSendError {
    Cdp(CdpError),
    Preflight,
    InputNotAccepted,
    SendNotReady,
    InvalidInput,
    ResponseNotObserved { conversation_id: Option<String> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatGptSendReceipt {
    pub conversation_id: String,
    pub expected_response_seen: bool,
}

/// Authenticated adapter bound to one browser instance, context,
/// and page target. Auth data never leaves the selected Chrome page.
pub struct ChatGptReader {
    cdp: PageConnection,
    account_scope: String,
    fresh_blank: bool, pub(crate) model: Option<String>, pub(crate) dot_warning: Option<Value>, // requested for the next send
}

impl ChatGptReader {
    pub(crate) fn from_connection(cdp: PageConnection, scope: &str, fresh_blank: bool) -> Self {
        Self { cdp, account_scope: scope.to_owned(), fresh_blank, model: None, dot_warning: None }
    }
    pub(crate) fn resume_verified_blank(&mut self) {
        if let PageConnection::Bezbrowser { created, .. } = &mut self.cdp { *created = true; self.fresh_blank = true; }
    }

    pub async fn account_scope_for_target(
        cdp: &mut CdpConnection,
    ) -> Result<String, ChatGptReadError> {
        let scope = cdp
            .evaluate(CHATGPT_ACCOUNT_SCOPE_EXPRESSION)
            .await
            .map_err(ChatGptReadError::Cdp)?;
        if scope.get("origin").and_then(Value::as_str) != Some("https://chatgpt.com") {
            return Err(ChatGptReadError::WrongOrigin);
        }
        scope
            .get("scope")
            .and_then(Value::as_str)
            .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_ascii_lowercase)
            .ok_or(ChatGptReadError::AccountMismatch)
    }

    pub async fn create_new_chat(
        browser_websocket_endpoint: &str,
        node_id: &str,
        instance_id: &str,
        browser_context_id: &str,
        expected_account_scope: &str,
        origin_port: Option<u16>,
    ) -> Result<Self, ChatGptReadError> {
        if expected_account_scope.len() != 64
            || !expected_account_scope
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ChatGptReadError::AccountMismatch);
        }
        let cdp = create_page_target_with_origin_port(
            browser_websocket_endpoint,
            "https://chatgpt.com",
            node_id,
            instance_id,
            browser_context_id,
            origin_port,
        )
        .await
        .map_err(ChatGptReadError::TargetCreate)?;
        let mut reader = Self {
            cdp: cdp.into(),
            account_scope: expected_account_scope.to_ascii_lowercase(),
            fresh_blank: true, model: None, dot_warning: None,
        };
        match reader.cdp.wait_for_origin("https://chatgpt.com").await {
            Ok(true) => {}
            Ok(false) => {
                reader.cdp.close_created_target().await;
                return Err(ChatGptReadError::WrongOrigin);
            }
            Err(error) => {
                reader.cdp.close_created_target().await;
                return Err(ChatGptReadError::Cdp(error));
            }
        }
        if let Err(error) = reader.verify_chat_mode().await {
            reader.cdp.close_created_target().await;
            return Err(error);
        }
        if let Err(error) = reader.verify_account_pin().await {
            reader.cdp.close_created_target().await;
            return Err(error);
        }
        Ok(reader)
    }

    pub async fn attach(
        endpoint: &str,
        identity: CdpTargetIdentity,
        expected_account_scope: &str,
    ) -> Result<Self, ChatGptReadError> {
        if expected_account_scope.len() != 64
            || !expected_account_scope
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ChatGptReadError::AccountMismatch);
        }
        let mut cdp = CdpConnection::connect_page(endpoint, identity)
            .await
            .map_err(ChatGptReadError::Cdp)?;
        let expected = expected_account_scope.to_ascii_lowercase();
        verify_chatgpt_scope(&mut cdp, &expected).await?;
        Ok(Self {
            cdp: cdp.into(),
            account_scope: expected,
            fresh_blank: false, model: None, dot_warning: None,
        })
    }

    pub async fn attach_via_browser(
        browser_websocket_endpoint: &str,
        identity: CdpTargetIdentity,
        expected_account_scope: &str,
        origin_port: Option<u16>,
    ) -> Result<Self, ChatGptReadError> {
        if expected_account_scope.len() != 64
            || !expected_account_scope
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(ChatGptReadError::AccountMismatch);
        }
        let mut cdp = match origin_port {
            Some(port) => {
                CdpConnection::connect_browser_with_origin_port(
                    browser_websocket_endpoint,
                    &identity.node_id,
                    &identity.instance_id,
                    port,
                )
                .await
            }
            None => {
                CdpConnection::connect_browser(
                    browser_websocket_endpoint,
                    &identity.node_id,
                    &identity.instance_id,
                )
                .await
            }
        }
        .map_err(ChatGptReadError::Cdp)?;
        cdp.attach_target(&identity.target_id, &identity.browser_context_id)
            .await
            .map_err(ChatGptReadError::Cdp)?;
        verify_chatgpt_scope(&mut cdp, expected_account_scope).await?;
        Ok(Self {
            cdp: cdp.into(),
            account_scope: expected_account_scope.to_ascii_lowercase(),
            fresh_blank: false, model: None, dot_warning: None,
        })
    }

    pub fn identity(&self) -> &CdpTargetIdentity {
        self.cdp.identity()
    }

    pub fn account_scope(&self) -> &str {
        &self.account_scope
    }

    pub(crate) async fn verify_chat_mode(&mut self) -> Result<(), ChatGptReadError> {
        let href = self.cdp.href().await.map_err(ChatGptReadError::Cdp)?;
        if href.as_str().is_some_and(native::regular_chat_url) {
            Ok(())
        } else {
            Err(ChatGptReadError::InvalidResponse)
        }
    }

    pub(crate) fn connection_mut(&mut self) -> &mut PageConnection {
        &mut self.cdp
    }

    /// Send exactly one harmless first prompt into a fresh task-owned chat.
    /// Every post-input uncertainty is returned to the caller; this method
    /// never retries a possibly accepted action.
    pub async fn send_first_message(
        &mut self,
        text: &str,
        expected_response_marker: &str,
    ) -> Result<ChatGptSendReceipt, ChatGptSendError> {
        if text.trim().is_empty()
            || !crate::domain::attachment::browser_message_fits(text)
            || expected_response_marker.trim().is_empty()
        {
            return Err(ChatGptSendError::InvalidInput);
        }
        use crate::adapters::browser::BrowserSubmitError;
        let (conversation_id, input_id) =
            self.submit_message(None, text)
                .await
                .map_err(|error| match error {
                    BrowserSubmitError::BeforeSend | BrowserSubmitError::Refused(_) => ChatGptSendError::Preflight,
                    BrowserSubmitError::Unknown => ChatGptSendError::ResponseNotObserved {
                        conversation_id: None,
                    },
                })?;
        for _ in 0..30 {
            match self.read_conversation_snapshot(&conversation_id).await.map(|s| s.messages) {
                Ok(messages) if response_seen(&messages, &input_id, expected_response_marker) => {
                    return Ok(ChatGptSendReceipt {
                        conversation_id,
                        expected_response_seen: true,
                    });
                }
                Ok(_) | Err(ChatGptReadError::ProviderStatus(404)) => {}
                Err(ChatGptReadError::Cdp(error)) => return Err(ChatGptSendError::Cdp(error)),
                Err(_) => break,
            }
            tokio::time::sleep(Duration::from_millis(1500)).await;
        }
        Err(ChatGptSendError::ResponseNotObserved {
            conversation_id: Some(conversation_id),
        })
    }

    pub async fn close(self) {
        self.cdp.close().await;
    }

    pub(crate) async fn close_checked(self) -> Result<(), CdpError> {
        self.cdp.close_checked().await
    }

    pub async fn close_created_chat(self) {
        self.cdp.close_created_target().await;
    }
}

async fn verify_chatgpt_scope(
    cdp: &mut CdpConnection,
    expected_account_scope: &str,
) -> Result<(), ChatGptReadError> {
    let scope = cdp
        .evaluate(CHATGPT_ACCOUNT_SCOPE_EXPRESSION)
        .await
        .map_err(ChatGptReadError::Cdp)?;
    check_chatgpt_scope(&scope, expected_account_scope)
}

fn check_chatgpt_scope(
    scope: &Value,
    expected_account_scope: &str,
) -> Result<(), ChatGptReadError> {
    if scope.get("origin").and_then(Value::as_str) != Some("https://chatgpt.com") {
        return Err(ChatGptReadError::WrongOrigin);
    }
    let expected = expected_account_scope.to_ascii_lowercase();
    if !["scope", "userioScope"]
        .iter()
        .any(|key| scope.get(key).and_then(Value::as_str) == Some(expected.as_str()))
    {
        return Err(ChatGptReadError::AccountMismatch);
    }
    Ok(())
}

const CHATGPT_ACCOUNT_SCOPE_EXPRESSION: &str = concat!("(", include_str!("account.js"), ")()");

fn response_seen(messages: &[NormalizedMessage], input_id: &str, marker: &str) -> bool {
    let mut turn = messages
        .iter()
        .skip_while(|m| m.id != input_id || m.role != Role::User);
    turn.next();
    turn.take_while(|m| m.role != Role::User)
        .any(|m| m.role == Role::Assistant && m.text.contains(marker))
}

mod normalization;
pub use normalization::normalize_conversation;

#[cfg(test)]
mod tests;
