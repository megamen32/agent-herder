use super::{json, session_id, Config, RpcError, Value};

fn watchdog_id(id: &str) -> Option<&str> {
    let id = id.strip_prefix("chatgpt::").unwrap_or(id);
    (!id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')).then_some(id)
}

fn special_status_from_seen(
    route: &str,
    session: &str,
    seen: Option<&super::super::seen_chats::Seen>,
) -> Option<Value> {
    if crate::adapters::chatgpt::dots::is_session(route) {
        let mut value =
            json!({"id":session,"status":"unknown","cacheMiss":"dot_room_status_unavailable"});
        if let Some(at) = seen.and_then(|seen| seen.at_ms) {
            value["lastActivityAt"] = json!(at);
        }
        return Some(value);
    }
    if crate::adapters::chatgpt::dot_tasks::is_session(route) {
        let mut value = json!({"id":session,"status":"unknown","cacheMiss":"dot_task_not_seen"});
        if let Some(task) = seen.and_then(|seen| seen.task.as_ref()) {
            value["status"] = json!(if task.status.as_deref() == Some("in_progress") {
                "running"
            } else {
                "idle"
            });
            value.as_object_mut().unwrap().remove("cacheMiss");
            if let Some(at) = seen.and_then(|seen| seen.at_ms) {
                value["lastActivityAt"] = json!(at);
            }
        }
        return Some(value);
    }
    None
}

fn special_status(config: &Config, route: &str, session: &str) -> Option<Value> {
    let known = super::super::seen_chats::known(config);
    special_status_from_seen(route, session, known.get(route))
}

fn unavailable_line(site: &str, cause: &dyn std::fmt::Debug) -> String {
    let cause: String = format!("{cause:?}")
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(80)
        .collect();
    format!("chatgpt watchdog unavailable site={site} cause={cause}")
}

fn why<E: std::fmt::Debug>(site: &'static str) -> impl FnOnce(E) -> RpcError {
    move |cause| {
        crate::adapters::chatgpt::diag_emit(&unavailable_line(site, &cause));
        RpcError::Unavailable
    }
}

#[test]
fn the_unavailable_line_names_site_and_cause_without_control_text() {
    assert_eq!(
        unavailable_line("preview", &"Transport"),
        "chatgpt watchdog unavailable site=preview cause=\"Transport\""
    );
    assert!(!unavailable_line("x", &"a\nb\u{7}c").contains('\n'));
    assert!(unavailable_line("x", &"y".repeat(500)).len() < 140);
}

/// A status read that arrives while a send is in flight: the runner cannot touch the tab now, so it says so
/// (an unknown status with its cause) instead of failing the read.
pub(super) fn while_busy(params: &Value) -> Result<Value, RpcError> {
    Ok(json!({"id": session_id(params)?, "status": "unknown", "cacheMiss": "write_in_flight"}))
}

#[test]
fn a_status_read_during_a_send_is_an_unknown_status_with_its_cause() {
    let answer = while_busy(&json!({"id": "chatgpt::abc"}));
    assert!(
        matches!(answer, Ok(ref v) if v["status"] == "unknown" && v["cacheMiss"] == "write_in_flight"),
        "{answer:?}"
    );
}

/// The watchdog's observation. While the profile is in its 429 cooldown the answer carries
/// `retry_after_ms` (in the body of a miss, in `error.data` of a refusal), so the caller backs off
/// instead of asking again every tick.
pub(super) async fn observe(
    config: &Config,
    params: &Value,
    sessions: Option<&mut super::Sessions>,
) -> Result<Value, RpcError> {
    let cooling = config
        .browser_id
        .as_deref()
        .and_then(crate::adapters::chatgpt::cooldown_remaining)
        .map(|secs| secs.saturating_mul(1000));
    observe_with(config, params, sessions, cooling).await
}

async fn observe_with(
    config: &Config,
    params: &Value,
    sessions: Option<&mut super::Sessions>,
    cooling: Option<u64>,
) -> Result<Value, RpcError> {
    let mut sessions = sessions;
    let route = session_id(params)
        .and_then(|session| super::Sessions::cached_route(config, session))
        .ok();
    let chat = route.as_deref().and_then(watchdog_id);
    let quiet_key = chat.map(|chat| super::quiet_poll::key(chat, params["statusOnly"] == true));
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
    // A chat whose turn ended and that the ring says nothing happened to since: the last real read answers, no claim.
    if let (Some(chat), Some(mcp), Some(browser)) = (
        chat,
        config.bezbrowser.clone(),
        config.browser_id.as_deref(),
    ) && let Some(entry) = quiet_key.as_deref().and_then(super::quiet_poll::recall)
        && now.saturating_sub(entry.at_ms) < super::quiet_poll::QUIET_FOR_MS
        && super::quiet_poll::reuse(
            &entry,
            now,
            super::super::ring_turn::of(mcp, browser, chat).await,
        )
    {
        return Ok(entry.value);
    }
    let result = observe_inner(config, params, sessions.as_deref_mut()).await;
    let settled = super::stuck_turn::settle(config, params, chat, sessions, result, cooling).await;
    if let (Some(key), Ok(value)) = (quiet_key.as_deref(), &settled) {
        super::quiet_poll::remember(key, value, now);
    }
    shape(settled, cooling)
}

/// Pure: add the back-off the cooldown asks for to a miss or a refusal.
fn shape(result: Result<Value, RpcError>, cooling: Option<u64>) -> Result<Value, RpcError> {
    match (result, cooling) {
        (Ok(mut value), Some(ms)) if value.get("cacheMiss").is_some() => {
            value["retry_after_ms"] = json!(ms);
            Ok(value)
        }
        (Err(RpcError::Unavailable), Some(ms)) => Err(RpcError::RateLimited(Some(ms))),
        (other, _) => other,
    }
}

#[test]
fn a_cooldown_adds_its_backoff_to_a_miss_and_to_a_refusal_only() {
    let miss = || Ok(json!({"id":"c","status":"unknown","cacheMiss":"no_mounted_tab"}));
    let hit = || Ok(json!({"id":"c","status":"idle","assistant":"x"}));
    assert_eq!(
        shape(miss(), Some(90_000)).unwrap()["retry_after_ms"],
        90_000
    );
    assert!(shape(miss(), None).unwrap().get("retry_after_ms").is_none());
    assert!(shape(hit(), Some(90_000))
        .unwrap()
        .get("retry_after_ms")
        .is_none());
    assert!(matches!(
        shape(Err(RpcError::Unavailable), Some(5_000)),
        Err(RpcError::RateLimited(Some(5_000)))
    ));
    assert!(matches!(
        shape(Err(RpcError::Unavailable), None),
        Err(RpcError::Unavailable)
    ));
    assert!(matches!(
        shape(Err(RpcError::Invalid), Some(5_000)),
        Err(RpcError::Invalid)
    ));
}

async fn observe_inner(
    config: &Config,
    params: &Value,
    sessions: Option<&mut super::Sessions>,
) -> Result<Value, RpcError> {
    if config.provider != super::Provider::ChatGpt {
        return Err(RpcError::Unsupported);
    }
    let route = super::Sessions::cached_route(config, session_id(params)?)?;
    let session = session_id(params)?;
    if let Some(value) = special_status(config, &route, &session) {
        return Ok(value);
    }
    let id = watchdog_id(&route).ok_or(RpcError::Invalid)?;
    let mcp = config.bezbrowser.clone().ok_or(RpcError::Unsupported)?;
    let browser = config.browser_id.as_deref().ok_or(RpcError::Unavailable)?;
    let display = params["statusOnly"] == true;
    let session = session_id(params)?;
    // A turn keeps this tab: a status read does not claim it (every claim is a new lease; the page script's events of the
    // running turn fall into the change). The turn comes from the ring; the cache is not read now.
    if super::super::page::turn_protected(mcp.clone(), browser, id).await {
        let mut miss = json!({"id": session, "status": "unknown", "cacheMiss": "turn_held"});
        if let Some((label, at)) = super::super::ring_turn::of(mcp.clone(), browser, id).await {
            miss["turn"] = json!(label);
            miss["turn_at_ms"] = json!(at);
        }
        return Ok(miss);
    }
    let mut turn = None;
    // A finished conversation is sampled through a short lease, never through the cached writer.
    if let Some(sessions) = sessions {
        sessions.release_finished_writer(config).await;
        if display
            && let Some(reader) = sessions
                .watchdog_reader(config, id)
                .map_err(why("watchdog_reader"))?
        {
            // The status answer reads a mounted tab elsewhere; the turn still comes from our own stream.
            turn = reader.page_signals(id).await.and_then(|s| s.turn.label());
        }
        if !display && let Some(reader) = sessions.watchdog_reader(config, id)? {
            let mut value = sample(reader, id, session).await;
            // The page's own stream, when our lease has its script: the turn's end without a guess from the DOM.
            match reader.page_signals(id).await.and_then(|s| s.turn.label()) {
                Some(label) => value["turn"] = json!(label),
                None => {
                    if let Some((label, at)) =
                        super::super::ring_turn::of(mcp.clone(), browser, id).await
                    {
                        value["turn"] = json!(label);
                        value["turn_at_ms"] = json!(at);
                    }
                }
            }
            return Ok(value);
        }
    }
    let reader = crate::adapters::chatgpt::passive::observe_cached(
        mcp.clone(),
        config.identity.clone(),
        browser,
        id,
        &config.scope,
    )
    .await;
    let reader = match reader {
        Ok(reader) => reader,
        Err(_) if !display => {
            return Ok(json!({"id":session,"status":"unknown","cacheMiss":"read_failed"}));
        }
        Err(error) => return Err(why("observe_cached")(error)),
    };
    let Some(mut reader) = reader else {
        let mut miss = json!({"id":session,"status":"unknown","cacheMiss":"no_mounted_tab"});
        // No tab shows the chat, but the script of whichever tab streamed it left its events in the browser's ring.
        if let Some(label) = turn {
            miss["turn"] = json!(label);
        } else if let Some((label, at)) =
            super::super::ring_turn::of(mcp.clone(), browser, id).await
        {
            miss["turn"] = json!(label);
            miss["turn_at_ms"] = json!(at);
        }
        return Ok(miss);
    };
    if !display {
        let result = sample(reader.reader_mut(), id, session).await;
        reader.close().await;
        return Ok(result);
    }
    // Text and activity are separate page reads: a settled status is trusted
    // only when it held on both sides of the text read.
    let mut turn_at = None;
    if turn.is_none()
        && let Some((label, at)) = super::super::ring_turn::of(mcp.clone(), browser, id).await
    {
        turn = Some(label);
        turn_at = Some(at);
    }
    let before = reader.read_cached_activity().await;
    let snapshot = reader.cached_preview().await;
    let after = reader.read_cached_activity().await;
    reader.close().await;
    let assistant = snapshot.map_err(why("preview"))?;
    let activity = match (before, after) {
        (Ok(before), Ok(after)) if before == after => Ok(before),
        (Err(error), _) | (_, Err(error)) => Err(error),
        _ => Ok(crate::adapters::browser::BrowserActivity::Unknown),
    };
    let status = match activity.map_err(why("activity"))? {
        crate::adapters::browser::BrowserActivity::Busy => "running",
        crate::adapters::browser::BrowserActivity::Idle => "idle",
        crate::adapters::browser::BrowserActivity::Unknown => "unknown",
    };
    let status = super::super::ring_turn::settled_status(status, turn, assistant.as_deref());
    let mut value = json!({"id":session,"status":status,"input":null,"assistant":assistant});
    if let Some(label) = turn {
        value["turn"] = json!(label);
    }
    if let Some(at) = turn_at {
        value["turn_at_ms"] = json!(at);
    }
    Ok(value)
}

async fn sample(
    reader: &mut crate::adapters::chatgpt::ChatGptReader,
    id: &str,
    session: &str,
) -> Value {
    let before = reader.session_activity(id).await;
    let snapshot = reader.snapshot_mode(id, false, true).await;
    let after = reader.session_activity(id).await;
    response(
        session,
        before.ok(),
        after.ok(),
        snapshot.ok().and_then(|(_, turn)| turn),
    )
}

use crate::adapters::browser::BrowserActivity;
fn response(
    session: &str,
    before: Option<BrowserActivity>,
    after: Option<BrowserActivity>,
    snapshot: Option<(String, String)>,
) -> Value {
    let status = match (before, after) {
        (Some(BrowserActivity::Busy), Some(BrowserActivity::Busy)) => "running",
        (Some(BrowserActivity::Idle), Some(BrowserActivity::Idle)) => "idle",
        _ => "unknown",
    };
    match snapshot {
        Some((input, text)) => {
            json!({"id":session,"status":status,"input":(!input.is_empty()).then_some(input),"assistant":text})
        }
        _ => json!({"id":session,"status":status,"cacheMiss":"snapshot"}),
    }
}

#[test]
fn status_requires_two_consistent_reads() {
    use BrowserActivity::*;
    let statuses = [Some(Busy), Some(Idle), Some(Unknown), None];
    for (i, before) in statuses.into_iter().enumerate() {
        for (j, after) in statuses.into_iter().enumerate() {
            let result = response("chat", before, after, Some((String::new(), String::new())));
            assert_eq!(
                result["status"],
                [
                    ["running", "unknown", "unknown", "unknown"],
                    ["unknown", "idle", "unknown", "unknown"],
                    ["unknown"; 4],
                    ["unknown"; 4]
                ][i][j]
            );
            assert!(result["input"].is_null());
        }
    }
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
        let value = observe(&config, &json!({"id":ID,"statusOnly":true}), None)
            .await
            .unwrap();
        assert_eq!(value["status"], status);
        assert!(value["assistant"].is_null());
        let missed = observe(&config, &json!({"id":ID}), None).await.unwrap();
        assert_eq!(
            missed["cacheMiss"],
            if mounted {
                "snapshot"
            } else {
                "no_mounted_tab"
            }
        );
        assert!(missed["assistant"].is_null());
        // The same miss while the profile cools down names its back-off.
        let cooling = observe_with(&config, &json!({"id":ID}), None, Some(90_000))
            .await
            .unwrap();
        assert_eq!(cooling["retry_after_ms"], 90_000);
        assert!(missed.get("retry_after_ms").is_none());
    }
}

#[test]
fn dot_and_task_status_misses_never_become_browser_routes() {
    let dot = "dot_12345678-1234-1234-1234-123456789abc_0123456789abcdef0123456789abcdef";
    let task = "dottask_0123456789abcdef0123456789abcdef";
    assert_eq!(
        special_status_from_seen(dot, dot, None).unwrap()["cacheMiss"],
        "dot_room_status_unavailable"
    );
    assert_eq!(
        special_status_from_seen(task, task, None).unwrap()["cacheMiss"],
        "dot_task_not_seen"
    );
    assert!(special_status_from_seen("chat-ordinary-123", "chat-ordinary-123", None).is_none());
    assert!(special_status(
        &config,
        "dot_bad_with_underscore",
        "dot_bad_with_underscore"
    )
    .is_none());
}
