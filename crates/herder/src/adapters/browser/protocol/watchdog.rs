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
    let display = params["statusOnly"] == true;
    let reader = crate::adapters::chatgpt::passive::observe_cached(
        mcp,
        config.identity.clone(),
        browser,
        id,
        &config.scope,
    )
    .await
    .map_err(|_| RpcError::Unavailable)?;
    let Some(mut reader) = reader else {
        return if display {
            Ok(json!({"id":session_id(params)?,"status":"unknown","cacheMiss":"no_mounted_tab"}))
        } else {
            Err(RpcError::Missing)
        };
    };
    // Text and activity are separate page reads: a settled status is trusted
    // only when it held on both sides of the text read.
    let before = reader.read_cached_activity().await;
    let snapshot = if display {
        reader.cached_preview().await.map(|text| (None, text))
    } else {
        reader
            .read_cached_conversation()
            .await
            .map(|(input, text)| (Some(input), Some(text)))
    };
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

#[tokio::test]
async fn display_keeps_cached_activity_without_relaxing_watchdog_evidence() {
    use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
    const ID: &str = "c0010000-0000-4000-8000-000000000001";
    struct Offline(bool);
    impl BrowserMcp for Offline {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            let href = format!("https://chatgpt.com/c/{ID}");
            Ok(match tool {
                "browser_tabs" if args["action"] == "list" => {
                    if self.0 {
                        json!({"tabs":[{"tabId":4,"url":href}]})
                    } else {
                        json!({"tabs":[]})
                    }
                }
                "browser_tab_claim" => json!({"lease":{"leaseId":"fixture"}}),
                "browser_tab_release" => Value::Null,
                "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                    let expr = args["params"]["expression"].as_str().unwrap();
                    let mut v = json!({"origin":"https://chatgpt.com","scope":"0".repeat(64),"href":href,"path":format!("/c/{ID}")});
                    if expr.starts_with("/* herder.chatgpt.activity") {
                        v["value"] = json!({"id":ID,"activity":"idle"});
                    }
                    if expr.starts_with("/* herder.chatgpt.read") {
                        assert!(expr.contains("\"gateDenied\":true"));
                        v["error"] = json!("cache_miss");
                    }
                    if expr.starts_with("/* herder.chatgpt.rendered") {
                        v["value"] = json!({"snapshot":"{}"});
                    }
                    json!({"result":{"value":v}})
                }
                "browser_cdp" => Value::Null,
                _ => panic!("unexpected operation: {tool}"),
            })
        }
    }
    let mut config = super::tests::config(super::Provider::ChatGpt);
    config.browser_id = Some("fixture".into());
    for (mounted, status) in [(false, "unknown"), (true, "idle")] {
        config.bezbrowser = Some(std::sync::Arc::new(Offline(mounted)));
        let value = observe(&config, &json!({"id":ID,"statusOnly":true}))
            .await
            .unwrap();
        assert_eq!(value["status"], status);
        assert!(value["assistant"].is_null());
        assert!(observe(&config, &json!({"id":ID})).await.is_err());
    }
}
