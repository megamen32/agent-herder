use herder::adapters::ahap::ReadFailure;
use herder::application::scoped_stop::watchlist::excerpt;
use herder::application::session_children::activity_ms;
use serde_json::{Value, json};

pub(super) async fn with_quota(mut value: Value) -> Value {
    let model = value["model"].as_str().unwrap_or("");
    let (provider, model) = value["provider"]
        .as_str()
        .map(|p| (p, model))
        .or_else(|| model.split_once('/'))
        .unwrap_or(("", model));
    value["interfaceQuota"] =
        herder::application::interface_quota::snapshot(provider, model, None, None).await;
    value
}

pub(super) fn snapshot(
    provider: &str,
    owner: &str,
    id: &str,
    read: Result<Value, ReadFailure>,
) -> Value {
    let value = match read {
        Ok(value) if value["id"] == id => value,
        Ok(_) => return ReadFailure::Identity.diagnostic(owner),
        Err(reason) => return reason.diagnostic(owner),
    };
    let Some(status @ ("running" | "idle" | "unknown")) = value["status"].as_str() else {
        return ReadFailure::Protocol.diagnostic(owner);
    };
    if status == "unknown" && value["cacheMiss"] == "no_mounted_tab" {
        let mut miss = json!({"status":"unknown","runtimeStatus":"unknown","provider":provider,
            "complete":false,"cacheMiss":"no_mounted_tab","assistant":null,
            "limitations":["Нет открытой вкладки этого чата. Текущий статус и ответ недоступны."]});
        // The stream of the chat is known from the browser's own ring of script events even without a tab.
        if herder::adapters::chatgpt::network_events::carry_turn(&mut miss, &value) {
            miss["status_authoritative"] = json!(true);
        }
        return miss;
    }
    if status == "unknown" && value["cacheMiss"] == "write_in_flight" {
        return json!({"status":"unknown","runtimeStatus":"unknown","provider":provider,
            "complete":false,"cacheMiss":"write_in_flight","assistant":null,
            "limitations":["В этот профиль сейчас идёт отправка сообщения: статус временно недоступен, повторите чтение."]});
    }
    if status == "unknown" && value["cacheMiss"] == "dot_state_unknown" {
        return json!({"status":"unknown","runtimeStatus":"unknown","provider":provider,
            "complete":false,"cacheMiss":"dot_state_unknown","assistant":null,"lastActivity":value["lastActivity"],
            "limitations":["Это чат Дота: занят ли он сейчас, без открытия его страницы не видно. Сообщения читаются как обычно."]});
    }
    let assistant = value["assistant"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| excerpt(s, 160));
    let mut out = json!({"status":status, "runtimeStatus":status, "assistant":assistant,
        "provider":provider, "source":"page_cache", "complete":false,
        "limitations":["Page cache only; provider failure history is unavailable."]});
    if value["lastActivity"].is_string() {
        out["lastActivity"] = value["lastActivity"].clone();
    }
    // The turn as the page's own stream reports it, when the runner holds that tab.
    herder::adapters::chatgpt::network_events::carry_turn(&mut out, &value);
    // The page cache of a tab can lag behind the page (a turn streamed into it never reaches the cache): its `idle` is
    // authoritative only when the page's own stream says so (`turn`). Readers that act on the status look at this flag.
    out["status_authoritative"] = json!(out["turn"].is_string());
    out
}

/// The status of a session whose adapter has no transcript to export: what `getSession` says.
pub(super) fn session_snapshot(provider: &str, owner: &str, id: &str, read: Result<Value, ReadFailure>) -> Value {
    let value = match read {
        Ok(Value::Null) => return ReadFailure::Missing.diagnostic(owner),
        Ok(value) if value["id"] == id => value,
        Ok(_) => return ReadFailure::Identity.diagnostic(owner),
        Err(reason) => return reason.diagnostic(owner),
    };
    let Some(status) = value["status"].as_str() else {
        return ReadFailure::Protocol.diagnostic(owner);
    };
    let known = status != "unknown";
    let mut out = json!({"status":status, "runtimeStatus":status, "provider":provider, "model":value["model"],
        "lastActivityAt":activity_ms(&value["lastActivity"]), "currentTask":value["currentTask"],
        "source":"session", "status_authoritative":known,
        "limitations":["Status only. Read session_messages for the answer."]});
    if value["meta"]["wait"].is_object() {
        out["wait"] = value["meta"]["wait"].clone();
    }
    if !known {
        out["complete"] = json!(false);
    }
    if status == "failed" && value["failure"].is_string() {
        out["failure"] = value["failure"].clone();
    }
    if status == "failed" && value["workerGoneTurn"].is_string() {
        out["workerGoneTurn"] = value["workerGoneTurn"].clone();
    }
    if status == "idle" && value["event"] == "completed" {
        out["event"] = json!("completed");
    }
    out
}

#[test]
fn a_session_without_a_transcript_still_has_a_status() {
    let wait = json!({"reason":"captcha","since":123,"until":null});
    let paused = session_snapshot("fixture", "a", "x", Ok(json!({"id":"x","status":"running","meta":{"wait":wait}})));
    assert_eq!(paused["wait"], wait);
    let of = |read| session_snapshot("web", "a", "x", read);
    for (status, key, value) in [("idle", "event", "completed"), ("failed", "failure", "quota exhausted")] {
        let seen = of(Ok(json!({"id":"x","status":status,(key):value})));
        assert_eq!(seen[key], value);
    }
    assert_eq!(of(Ok(json!({"id":"x","status":"failed","workerGoneTurn":"turn"})))["workerGoneTurn"], "turn");
    for (status, known) in [("running", true), ("idle", true), ("unknown", false)] {
        let seen = of(Ok(json!({"id":"x","status":status})));
        assert_eq!(seen["status"], status);
        assert_eq!(seen["status_authoritative"], known);
    }
    for read in [
        Ok(Value::Null),
        Ok(json!({"id":"y","status":"idle"})),
        Ok(json!({"id":"x"})),
        Err(ReadFailure::RpcTimeout),
    ] {
        let seen = of(read);
        assert_eq!(seen["owner"], "a");
        assert!(seen.get("status").is_none());
    }
}

/// Readers of a status (a message kept until the session is idle, a wait for its turn) take the time as milliseconds and
/// refuse a snapshot marked incomplete.
#[test]
fn a_known_status_without_a_transcript_is_whole_and_tells_its_time_in_ms() {
    for (at, ms) in [(json!("1970-01-01T00:00:00.010Z"), json!(10)), (json!(10), json!(10)), (json!("?"), Value::Null), (Value::Null, Value::Null)] {
        let seen = session_snapshot("claude", "a", "x", Ok(json!({"id":"x","status":"idle","lastActivity":at})));
        assert_eq!((&seen["lastActivityAt"], seen.get("complete")), (&ms, None), "{at}");
    }
    let unsure = session_snapshot("claude", "a", "x", Ok(json!({"id":"x","status":"unknown"})));
    assert_eq!(unsure["complete"], false);
}

#[test]
fn a_cached_status_is_authoritative_only_with_the_pages_own_turn() {
    let idle = |extra: Value| {
        let mut read = json!({"id": "x", "status": "idle", "assistant": "old"});
        read.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        snapshot("web", "a", "x", Ok(read))
    };
    assert_eq!(idle(json!({}))["status_authoritative"], false);
    assert_eq!(idle(json!({"turn": "ended"}))["status_authoritative"], true);
    assert_eq!(idle(json!({"turn": "running"}))["status_authoritative"], true);
    assert_eq!(idle(json!({"turn": "garbage"}))["status_authoritative"], false);
}

#[test]
fn a_dot_without_a_known_state_says_why_and_a_listed_task_keeps_its_time() {
    let at = "2026-12-28T00:00:00.000Z";
    let room = snapshot("chatgpt", "a", "x", Ok(json!({"id":"x","status":"unknown","cacheMiss":"dot_state_unknown","lastActivity":at})));
    assert_eq!((&room["status"], &room["cacheMiss"], &room["lastActivity"]), (&json!("unknown"), &json!("dot_state_unknown"), &json!(at)));
    let task = snapshot("chatgpt", "a", "x", Ok(json!({"id":"x","status":"running","lastActivity":at})));
    assert_eq!((&task["status"], &task["lastActivity"], &task["status_authoritative"]), (&json!("running"), &json!(at), &json!(false)));
}

#[test]
fn a_status_read_during_a_send_says_so_and_stays_unknown() {
    let r = snapshot("web", "a", "x", Ok(json!({"id":"x","status":"unknown","cacheMiss":"write_in_flight"})));
    assert_eq!(r["status"], "unknown");
    assert_eq!(r["cacheMiss"], "write_in_flight");
    assert!(r["limitations"][0].as_str().is_some_and(|l| l.contains("отправка")));
}

#[test]
fn only_matching_cached_activity_is_a_status() {
    let missing = snapshot(
        "web",
        "a",
        "x",
        Ok(json!({"id":"x","status":"unknown","cacheMiss":"no_mounted_tab"})),
    );
    assert_eq!(missing["cacheMiss"], "no_mounted_tab");
    assert_eq!(missing["status"], "unknown");
    assert!(missing.get("source").is_none());
    for status in ["idle", "running", "unknown"] {
        let r = snapshot("web", "a", "x", Ok(json!({"id":"x","status":status})));
        assert_eq!(r["status"], status);
        assert_eq!(r["complete"], false);
    }
    for read in [
        Ok(json!({"id":"y","status":"idle","assistant":"private"})),
        Ok(json!({"id":"x","status":"completed"})),
        Err(ReadFailure::RpcTimeout),
    ] {
        let r = snapshot("web", "a", "x", read);
        assert_eq!(r["owner"], "a");
        assert!(r.get("status").is_none());
        assert!(!r.to_string().contains("private"));
    }
}

