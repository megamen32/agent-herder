// A profile cooldown the owner names keeps its retry through the page and the claim.
use super::*;
use crate::adapters::cdp::CdpError;
use crate::application::completion::ParentSinkError;
use serde_json::{Value, json};

/// Fake bezbrowser: the account listing names one chat tab; the owner's pre-check refuses the
/// chat's claim with its cooldown and the retry the owner names.
struct ClaimCooling {
    retry_after_ms: u64,
}

impl BrowserMcp for ClaimCooling {
    fn call(&self, tool: &str, _: Value) -> Result<Value, ParentSinkError> {
        if tool == "browser_tabs" {
            return Ok(json!({"tabs":[{"tabId":1,"url":"https://chatgpt.com/c/abc"}]}));
        }
        Err(ParentSinkError {
            code: "browser_chat_tool_error",
            retry_at: None,
            retry_after_ms: Some(self.retry_after_ms),
            message: "owner_read_cooling_down".into(),
        })
    }
}

#[tokio::test]
async fn autopilot_passive_chat_claim_cooldown_keeps_the_owner_retry() {
    let identity = CdpTargetIdentity {
        node_id: "node".into(),
        instance_id: "instance".into(),
        browser_context_id: "bt-1".into(),
        target_id: "bezbrowser".into(),
    };
    let mcp = Arc::new(ClaimCooling { retry_after_ms: 240_000 });
    let result = observe(mcp, identity, "bt-1", "abc", "acct").await;
    assert!(
        matches!(result, Err(PassiveError::RateLimited(Some(240_000)))),
        "a chat claim refused for the owner cooldown must keep its retry: {:?}",
        result.map(|reader| reader.is_some())
    );
}

#[test]
fn only_a_cooldown_page_failure_keeps_its_retry() {
    for (error, expected) in [
        (CdpError::RateLimited { retry_after_ms: 240_000 }, PassiveError::RateLimited(Some(240_000))),
        (CdpError::Protocol, PassiveError::Transport),
        (CdpError::TabNotFound, PassiveError::Transport),
        (CdpError::OutcomeUnknown { request_id: 7 }, PassiveError::Transport),
    ] {
        assert_eq!(cdp_passive_error(&error), expected, "{error:?}");
    }
}

#[test]
fn a_cooldown_page_failure_is_a_cooldown_on_the_read_path_too() {
    assert_eq!(
        classify_read_error(&ChatGptReadError::Cdp(CdpError::RateLimited { retry_after_ms: 9_000 })),
        PassiveError::RateLimited(Some(9_000))
    );
    assert_eq!(classify_read_error(&ChatGptReadError::Cdp(CdpError::Protocol)), PassiveError::Transport);
}
