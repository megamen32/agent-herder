use super::Provider;

pub(super) fn cold_refusal(provider: Provider, params: &super::Value) -> Result<super::Value, super::RpcError> {
    let id = super::session_id(params)?;
    let (_, key, _) = super::send_options(provider, &params["options"])?;
    Ok(serde_json::json!({"inputId":key,"sessionId":id,"harness":provider.name(),
        "ok":false,"notSubmitted":true,"admission":"not_submitted",
        "reason":super::BrowserSubmitError::BeforeSend.refusal_reason()}))
}

/// Pure: what is wrong with the send options, as a short code for the log (never the text itself).
pub(super) fn options_problem(provider: Provider, options: &super::Value) -> &'static str {
    let Some(object) = options.as_object() else { return "options_not_an_object" };
    match object.get("message").and_then(super::Value::as_str) {
        None => "message_missing",
        Some(text) if text.encode_utf16().count() > provider.message_units() => "message_too_long",
        Some(text) if text.trim().is_empty() && !object.contains_key("attachments") => "message_empty",
        Some(text) if provider == Provider::Zai && !crate::domain::attachment::has_browser_caption(text) => "caption_missing",
        Some(_) => "options_not_accepted",
    }
}

/// Options the runner refuses before any tab is touched: nothing was sent, so the answer says so (a bare `Invalid` was read by
/// the owner as an unknown outcome and held the session for ten minutes, live 24.12), and the log names the problem.
pub(super) fn refused_options(provider: Provider, id: &str, options: &super::Value) -> super::Value {
    let problem = options_problem(provider, options);
    crate::adapters::chatgpt::diag_emit(&format!("chatgpt sendMessage refused before any send: {problem}"));
    let key = options.get("inputId").and_then(super::Value::as_str).filter(|k| !k.is_empty() && k.len() <= 4096 && !k.chars().any(char::is_control)).unwrap_or("-");
    let units = options.get("message").and_then(super::Value::as_str).map(|text| text.encode_utf16().count());
    serde_json::json!({"inputId":key,"sessionId":id,"harness":provider.name(),
        "ok":false,"notSubmitted":true,"admission":"not_submitted",
        // Too long is named apart: the sender can only shorten the text, sending it again as it is fails again.
        "reason":if problem == "message_too_long" { Some(problem) } else { super::BrowserSubmitError::BeforeSend.refusal_reason() },
        // What the sender needs to shorten the text (numbers and a code, never the text).
        "detail":{"code":problem,"units":units,"limitUnits":provider.message_units()}})
}

#[test]
fn a_refused_send_names_its_problem_and_says_that_nothing_was_sent() {
    use serde_json::json;
    let long = json!({"message":"я".repeat(24_001),"inputId":"k"});
    assert_eq!(options_problem(Provider::ChatGpt, &long), "message_too_long");
    assert_eq!(options_problem(Provider::ChatGpt, &json!({"inputId":"k"})), "message_missing");
    assert_eq!(options_problem(Provider::ChatGpt, &json!({"message":"  ","inputId":"k"})), "message_empty");
    assert_eq!(options_problem(Provider::ChatGpt, &json!("x")), "options_not_an_object");
    let result = refused_options(Provider::ChatGpt, "chat", &long);
    assert_eq!((result["notSubmitted"].as_bool(), result["admission"].as_str(), result["inputId"].as_str()), (Some(true), Some("not_submitted"), Some("k")));
    assert!(result.get("admissionUnknown").is_none());
    assert_eq!(result["reason"], "message_too_long", "the sender is told the real reason");
    assert_eq!(refused_options(Provider::ChatGpt, "chat", &json!({"inputId":"k"}))["reason"], "browser_before_send");
    assert_eq!((result["detail"]["code"].as_str(), result["detail"]["units"].as_u64(), result["detail"]["limitUnits"].as_u64()), (Some("message_too_long"), Some(24_001), Some(24_000)));
}

#[test]
fn cold_miss_preserves_not_submitted_evidence() {
    let result = cold_refusal(Provider::ChatGpt, &serde_json::json!({"id":"missing","options":{"inputId":"once","message":"hello"}})).unwrap();
    assert_eq!(result["admission"], "not_submitted");
    assert_eq!(result["notSubmitted"], true);
    assert_eq!(result["inputId"], "once");
}

/// The local uncertainty receipt uses the already opted-in observation envelope.
pub(super) fn local_draft_history(config: &super::Config, method: &str, params: &super::Value) -> Option<super::Value> {
    if method != "getSessionMessages" || params.get("recoverInputId").is_some() || params.get("confirmMessageId").is_some() {
        return None;
    }
    limit(params.get("limit"), 100, 200).ok()?;
    let observation = params.get("includeIndexObservation").map_or(Some(false), super::Value::as_bool)?;
    let id = super::session_id(params).ok()?;
    super::Sessions::unknown_local_history(config, id).then(||
        if observation { super::json!({"messages":[],"index_observations":[],"draft_history_unknown":true}) }
        else { super::json!([]) })
}

/// Legacy callers receive a message array; the owner opts into indexing evidence.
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
        "getArchiveObservation",
        "getRecoveryBoundary",
        "getRawTranscript",
        "createSession",
        "sendMessage",
        "getMessageAdmission",
        "cancelTurn",
        "getMessageAttachment",
        "archiveSession",
        "unarchiveSession",
        "watchdogObserve",
        "chatgptBinding",
        "sessionHandoff",
        "clickHandoff",
        "listExtensions",
        "applyExtension",
    ];
    METHODS
        .iter()
        .copied()
        .filter(|method| match *method {
            // Z.ai archives its own conversation at once; ChatGPT is hidden in the herder registry, and the site follows
            // for the chats herder opened (`sessions::site_archive`).
            "archiveSession" => bezbrowser && matches!(provider, Provider::Zai | Provider::ChatGpt),
            // The send journal and native Dot room export are ChatGPT-only.
            "getMessageAdmission" | "getRawTranscript" => provider == Provider::ChatGpt,
            "unarchiveSession" | "watchdogObserve" | "getArchiveObservation" | "sessionHandoff" | "clickHandoff" | "listExtensions" | "applyExtension" => {
                bezbrowser && provider == Provider::ChatGpt
            }
            _ => true,
        })
        .collect()
}

/// The owner hides this provider's rows in its registry; the adapter archives the chat itself later.
pub(super) fn registry_archive(provider: Provider) -> bool {
    provider == Provider::ChatGpt
}

#[test]
fn dot_room_export_is_only_advertised_on_chatgpt() {
    for provider in [Provider::ChatGpt, Provider::Zai, Provider::DeepSeek] {
        assert_eq!(
            available(provider, false).contains(&"getRawTranscript"),
            provider == Provider::ChatGpt
        );
    }
}

#[test]
fn archive_follows_the_transport_and_the_provider() {
    for provider in [Provider::ChatGpt, Provider::Zai, Provider::DeepSeek] {
        for bez in [false, true] {
            let methods = available(provider, bez);
            assert_eq!(
                methods.contains(&"archiveSession"),
                bez && provider != Provider::DeepSeek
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
            let methods = available(provider, bez);
            assert_eq!(methods.contains(&"watchdogObserve"), bez && provider == Provider::ChatGpt);
            assert_eq!(methods.contains(&"getArchiveObservation"), bez && provider == Provider::ChatGpt);
        }
    }
}

#[test]
fn page_methods_are_only_advertised_on_chatgpt_bezbrowser() {
    for provider in [Provider::ChatGpt, Provider::Zai, Provider::DeepSeek] {
        for bez in [false, true] {
            let methods = available(provider, bez);
            for method in ["sessionHandoff", "clickHandoff", "listExtensions", "applyExtension"] {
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
    for (size, accepted) in [(16_001, true), (24_000, true), (24_001, false)] {
        let value = serde_json::json!({"message":"x".repeat(size),"inputId":"key"});
        assert_eq!(super::send_options(super::Provider::ChatGpt, &value).is_ok(), accepted);
    }
    // Nobody measured the longest message of the other sites: they keep the smaller limit.
    for (size, accepted) in [(16_000, true), (16_001, false)] {
        let value = serde_json::json!({"message":"x".repeat(size),"inputId":"key"});
        assert_eq!(super::send_options(super::Provider::DeepSeek, &value).is_ok(), accepted);
    }
    // The size of the autopilot's questions of 24.12: 9,000 Russian characters, 15 KB. In units this is fine.
    let russian = serde_json::json!({"message":"я".repeat(9_000),"inputId":"key"});
    assert!(super::send_options(super::Provider::ChatGpt, &russian).is_ok());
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
