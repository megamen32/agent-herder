use super::Provider;

pub(super) fn cold_refusal(provider: Provider, params: &super::Value) -> Result<super::Value, super::RpcError> {
    let id = super::session_id(params)?;
    let (_, key, _) = super::send_options(provider, &params["options"])?;
    Ok(serde_json::json!({"inputId":key,"sessionId":id,"harness":provider.name(),
        "ok":false,"notSubmitted":true,"admission":"not_submitted",
        "reason":super::BrowserSubmitError::BeforeSend.refusal_reason()}))
}

#[test]
fn cold_miss_preserves_not_submitted_evidence() {
    let result = cold_refusal(Provider::ChatGpt, &serde_json::json!({"id":"missing","options":{"inputId":"once","message":"hello"}})).unwrap();
    assert_eq!(result["admission"], "not_submitted");
    assert_eq!(result["notSubmitted"], true);
    assert_eq!(result["inputId"], "once");
}

/// Legacy AHAP callers receive the same message array. The owner explicitly
/// opts into a separate evidence envelope used only for indexing.
pub(super) fn message_response(mut messages: super::Value, include_observation: bool) -> Result<super::Value, super::RpcError> {
    use super::{Value, RpcError, json};
    let rows = messages.as_array_mut().ok_or(RpcError::Unavailable)?;
    let mut evidence = Vec::new();
    for row in rows {
        if let Some(row) = row.as_object_mut() {
            let metadata = row.remove("_herder_index");
            if include_observation
                && let (Some(id), Some(metadata)) =
                    (row.get("id").and_then(Value::as_str), metadata)
            {
                evidence.push(json!({"id":id,"metadata":metadata}));
            }
        }
    }
    if include_observation {
        Ok(json!({"messages":messages,"index_observations":evidence}))
    } else {
        Ok(messages)
    }
}

pub(super) fn available(provider: Provider, bezbrowser: bool) -> Vec<&'static str> {
    const METHODS: &[&str] = &[
        "init",
        "listSessions",
        "getSession",
        "getSessionMessages",
        "getRecoveryBoundary",
        "createSession",
        "sendMessage",
        "cancelTurn",
        "getMessageAttachment",
        "archiveSession",
        "watchdogObserve",
        "chatgptBinding",
        "sessionHandoff",
        "clickHandoff",
    ];
    METHODS
        .iter()
        .copied()
        .filter(|method| match *method {
            // Only Z.ai archives its own conversation; ChatGPT is hidden in the herder registry.
            "archiveSession" => bezbrowser && provider == Provider::Zai,
            "watchdogObserve" | "sessionHandoff" | "clickHandoff" => {
                bezbrowser && provider == Provider::ChatGpt
            }
            _ => true,
        })
        .collect()
}

/// The owner hides this provider's rows in its registry; the chat itself is never archived.
pub(super) fn registry_archive(provider: Provider) -> bool {
    provider == Provider::ChatGpt
}

#[test]
fn archive_follows_the_transport_and_the_provider() {
    for provider in [Provider::ChatGpt, Provider::Zai, Provider::DeepSeek] {
        for bez in [false, true] {
            let methods = available(provider, bez);
            assert_eq!(
                methods.contains(&"archiveSession"),
                bez && provider == Provider::Zai
            );
            assert_eq!(registry_archive(provider), provider == Provider::ChatGpt);
            assert!(methods.contains(&"cancelTurn"));
        }
    }
}

#[test]
fn watchdog_observation_is_only_advertised_on_chatgpt_bezbrowser() {
    for provider in [Provider::ChatGpt, Provider::Zai, Provider::DeepSeek] {
        for bez in [false, true] {
            assert_eq!(available(provider, bez).contains(&"watchdogObserve"), bez && provider == Provider::ChatGpt);
        }
    }
}

#[test]
fn handoff_methods_are_only_advertised_on_chatgpt_bezbrowser() {
    for provider in [Provider::ChatGpt, Provider::Zai, Provider::DeepSeek] {
        for bez in [false, true] {
            let methods = available(provider, bez);
            for method in ["sessionHandoff", "clickHandoff"] {
                assert_eq!(
                    methods.contains(&method),
                    bez && provider == Provider::ChatGpt,
                    "{method} {provider:?} bezbrowser={bez}"
                );
            }
        }
    }
}
pub(in crate::adapters::browser) fn stored_error(error: std::io::Error) -> super::RpcError {
    match error.kind() {
        std::io::ErrorKind::NotFound => super::RpcError::Missing,
        _ => {
            // The store refuses a hundredth draft: that one is told apart, it filled up with our own chats (live 24.12).
            super::super::cause::note(if error.to_string().contains("100 drafts") { "draft_limit" } else { "draft_store_failed" });
            super::RpcError::Unavailable
        }
    }
}

/// The most rows of one listing, for a caller that names a limit.
pub(super) const LISTED: usize = 2048;

pub(super) fn limit(
    value: Option<&serde_json::Value>,
    default: usize,
    cap: usize,
) -> Result<usize, super::RpcError> {
    match value {
        None => Ok(default),
        Some(v) => v
            .as_u64()
            .filter(|n| *n > 0)
            .map(|n| n.min(cap as u64) as usize)
            .ok_or(super::RpcError::Invalid),
    }
}
#[test]
fn chatgpt_message_byte_limit() {
    for (size, accepted) in [(12_000, true), (16_001, false)] {
        let value = serde_json::json!({"message":"x".repeat(size),"inputId":"key"});
        assert_eq!(super::send_options(super::Provider::ChatGpt, &value).is_ok(), accepted);
    }
}
pub(super) fn read_error(reason: super::RpcError, id: &serde_json::Value) -> serde_json::Value {
    use super::RpcError;
    let (message, error, retry) = match reason {
        RpcError::Identity => ("provider, account or target identity mismatch", "identity_mismatch", None),
        RpcError::Missing => ("browser session not found", "not_found", None),
        RpcError::RateLimited(ms) => ("provider rate limit", "rate_limited", ms),
        // Our own pause names itself: it is not a provider's 429.
        RpcError::Paused(code, ms) => ("herder read pause", code, Some(ms)),
        _ => unreachable!(),
    };
    serde_json::json!({"jsonrpc":"2.0","id":id,"error":{"code":-32000,"message":message,
        "data":{"error":error,"retry_after_ms":retry}}})
}

#[test]
fn a_pause_of_ours_names_its_own_code_and_a_rate_limit_stays_a_rate_limit() {
    use super::RpcError;
    let frame = |error| read_error(error, &serde_json::json!(1));
    let paused = frame(RpcError::Paused("draft_stale", 300_000));
    assert_eq!((paused["error"]["data"]["error"].as_str(), paused["error"]["data"]["retry_after_ms"].as_u64()), (Some("draft_stale"), Some(300_000)));
    assert_eq!(frame(RpcError::RateLimited(Some(5_000)))["error"]["data"]["error"], "rate_limited");
}
