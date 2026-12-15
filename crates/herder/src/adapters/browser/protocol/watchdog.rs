use super::{Config, RpcError, Value, json, session_id};

fn watchdog_id(id: &str) -> Option<&str> {
    let id = id.strip_prefix("chatgpt::").unwrap_or(id);
    (!id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')).then_some(id)
}

pub(super) async fn observe(config: &Config, params: &Value) -> Result<Value, RpcError> {
    if config.provider != super::Provider::ChatGpt {
        return Err(RpcError::Unsupported);
    }
    let route = super::Sessions::cached_route(config, session_id(params)?)?;
    let id = watchdog_id(&route).ok_or(RpcError::Invalid)?;
    let mcp = config.bezbrowser.clone().ok_or(RpcError::Unsupported)?;
    let browser = config.browser_id.as_deref().ok_or(RpcError::Unavailable)?;
    let mut reader = crate::adapters::chatgpt::passive::observe_cached(
        mcp,
        config.identity.clone(),
        browser,
        id,
        &config.scope,
    )
    .await
    .map_err(|_| RpcError::Unavailable)?
    .ok_or(RpcError::Missing)?;
    // Text and activity are separate page reads: a settled status is trusted
    // only when it held on both sides of the text read.
    let before = reader.read_cached_activity().await;
    let snapshot = reader.read_cached_conversation().await;
    let after = reader.read_cached_activity().await;
    reader.close().await;
    let (input, assistant) = snapshot.map_err(|_| RpcError::Unavailable)?;
    let activity = match (before, after) {
        (Ok(before), Ok(after)) if before == after => Ok(before),
        (Err(error), _) | (_, Err(error)) => Err(error),
        _ => Ok(crate::adapters::browser::BrowserActivity::Unknown),
    };
    let status = match activity.map_err(|_| RpcError::Unavailable)? {
        crate::adapters::browser::BrowserActivity::Busy => "running",
        crate::adapters::browser::BrowserActivity::Idle => "idle",
        crate::adapters::browser::BrowserActivity::Unknown => "unknown",
    };
    Ok(json!({"id":session_id(params)?,"status":status,"input":input,"assistant":assistant}))
}

#[test]
fn watchdog_accepts_only_exact_chatgpt_conversation_ids() {
    assert_eq!(watchdog_id("chatgpt::abc-123"), Some("abc-123"));
    assert_eq!(watchdog_id("abc-123"), Some("abc-123"));
    for bad in ["zai::abc", "draft%3Aabc", "abc/def", "", "abc?x"] {
        assert_eq!(watchdog_id(bad), None);
    }
}
