use super::*;
use crate::adapters::{claude::{channels::address, own_limit::{self, OwnLimit}}, limit_resets::claude_reset_ms};
use crate::application::coordination::{channel_store::ChannelStore, mailbox_choice::{cut, live, wants_more}, mailbox_cold};

/// Pages behind the newest hundred events, under a second each. A thousand events at once pass the 4 MiB that
/// one answer may have.
const BACK_PAGES: usize = 10;

#[test]
fn newest_usage_only() {
    let events = json!([{"payload":{"type":"user"}},
        {"payload":{"type":"assistant","message":{"usage":{"input_tokens":4,"cache_creation_input_tokens":7,"cache_read_input_tokens":11}}}},
        {"payload":{"type":"assistant","message":{"usage":{"input_tokens":99}}}}]);
    let rows = events.as_array().unwrap();
    assert_eq!(context_tokens(rows), Some(22));
    assert_eq!(context_tokens(&rows[2..]), None);
}

fn context_tokens(events: &[Value]) -> Option<u64> {
    let latest = events.iter().find(|e| e["payload"]["type"] == "assistant")?;
    let usage = &latest["payload"]["message"]["usage"];
    usage["input_tokens"].as_u64()?.checked_add(usage["cache_creation_input_tokens"].as_u64()?)?
        .checked_add(usage["cache_read_input_tokens"].as_u64()?)
}

#[cfg(test)]
pub(crate) fn observation(page: &Value, now: i64) -> Value { observe(page, now, None) }

fn observe(page: &Value, now: i64, own: Option<OwnLimit>) -> Value {
    let event = page["data"].as_array().into_iter().flatten()
        .find(|e| e["payload"]["type"] == "rate_limit_event").unwrap_or(&Value::Null);
    let info = &event["payload"]["rate_limit_info"];
    let window = info["rateLimitType"].as_str();
    let reset = claude_reset_ms(info).or_else(|| claude_reset_ms(&info["unifiedWindows"][window?]));
    let status = match (info["status"].as_str(), reset) {
        (Some("rejected"), Some(t)) if t > now => "limited",
        (Some("rejected"), Some(_)) | (Some("allowed" | "allowed_warning"), _) => "ok",
        _ => "unknown",
    };
    let held = own.filter(|_| status != "limited")
        .and_then(|own| own_limit::reached(own, &own_limit::of_event(&event["payload"]), now));
    if let Some((window, used, reset)) = held {
        return json!({"status":"limited","window":window,"resets_at_ms":reset,"seen_at":said_at(event),"own":true,"used_percent":used});
    }
    json!({"status":status,"window":window,"resets_at_ms":reset,"seen_at":said_at(event)})
}

impl Web {
    pub(super) async fn with_limit(&self, call: &Call, id: &str, now: &str) -> Result<Value, Fault> {
        let section = mailbox_cold::settings().unwrap_or_default();
        self.observed(call, id, now, &section, ChannelStore::from_env()).await
    }

    /// Reads on behind the first page until the cut is full. What could not be read is left out.
    async fn read_back(&self, path: &str, page: &mut Value) {
        let started = tokio::time::Instant::now();
        for _ in 0..BACK_PAGES {
            let Some(events) = page["data"].as_array() else { return };
            let next = match &page["next_cursor"] {
                Value::String(next) if !next.is_empty() => next.clone(),
                Value::Number(next) => next.to_string(),
                _ => return,
            };
            let words = cut(&events.iter().rev().cloned().collect::<Vec<_>>());
            if !wants_more(&words) || started.elapsed() > self.patience { return; }
            let query = [("limit", "300"), ("sort_order", "desc"), ("cursor", next.as_str())];
            let Ok(mut older) = self.fetch(path, &query, false).await else { return };
            let Some(rows) = older.get_mut("data").and_then(Value::as_array_mut).map(std::mem::take) else { return };
            if let Some(events) = page["data"].as_array_mut() { events.extend(rows); }
            page["next_cursor"] = older["next_cursor"].take();
        }
    }

    async fn observed(&self, call: &Call, id: &str, now: &str, section: &Value, store: Option<ChannelStore>) -> Result<Value, Fault> {
        let mut row = match address(id) {
            Some(at) => self.channel_call(at, call).await?,
            None => session(&self.get(id).await?, now).ok_or(ERROR)?,
        };
        let current = row["meta"]["sessionId"].as_str().unwrap_or(id);
        let path = format!("../code/sessions/{}/events", current.replacen("session_", "cse_", 1));
        let mut page = if web_id(current) {
            self.fetch(&path, &[("limit", "100"), ("sort_order", "desc")], false).await.unwrap_or_default()
        } else { Value::Null };
        let now = chrono::DateTime::parse_from_rfc3339(now).map_err(|_| ERROR)?.timestamp_millis();
        let mut limit = observe(&page, now, own_limit::read(now));
        if limit["status"] == "unknown" { limit["warning"] = json!("No usable Claude limit observation"); }
        row["meta"]["limit"] = limit;
        let cfg = &section["hand_over"];
        let store = store.filter(|_| web_id(id) && matches!(cfg["share"].as_u64(), Some(1..=100)));
        let session = format!("claude-web:{id}");
        let mut seen = json!({});
        let model = page["data"].as_array().into_iter().flatten().find(|e| e["payload"]["type"] == "assistant")
            .map(|e| e["payload"]["message"]["model"].clone()).unwrap_or_default();
        // Only a chat that may be handed over needs more of its past than the newest events.
        let state = json!({"status":row["status"],"model":model,"lastActivityAt":row["lastActivity"]});
        if store.is_some() && live::is_cold(section, &state, now) { self.read_back(&path, &mut page).await; }
        if let Some(events) = page.get_mut("data").and_then(Value::as_array_mut) {
            row["meta"]["turnTimes"] = json!(events.iter().take(100)
                .filter(|e| matches!(e["payload"]["type"].as_str(), Some("result" | "assistant")))
                .map(|e| &e["created_at"]).collect::<Vec<_>>());
            let Some(tokens) = context_tokens(events) else {
                if let Some(store) = store { let _ = live::remember(&store, cfg, &session, &seen); }
                return Ok(row);
            };
            row["meta"]["contextTokens"] = json!(tokens);
            if let Some(last) = events.iter().find(|e| e["payload"]["type"] == "assistant") {
                if !row["model"].is_string() { row["model"] = last["payload"]["message"]["model"].clone(); }
            }
            events.reverse();
            let summary = cut(events);
            row["meta"]["cutChars"] = json!(summary.chars().count());
            if store.is_some() {
                seen = json!({"status":row["status"],"model":row["model"],"lastActivityAt":row["lastActivity"],
                    "meta":{"contextTokens":tokens,"cut":summary}});
            }
        }
        if let Some(store) = store { let _ = live::remember(&store, cfg, &session, &seen); }
        Ok(row)
    }
}

#[test]
fn only_the_latest_explicit_refusal_before_reset_counts() {
    let event = |status: &str| json!({"payload":{"type":"rate_limit_event","rate_limit_info":{
        "status":status,"resetsAt":10,"utilization":0.99}}});
    let hit = event("rejected");
    for (data, now, expected) in [
        (json!([hit]), 9999, "limited"), (json!([hit]), 10000, "ok"),
        (json!([event("allowed"), hit]), 1, "ok"), (json!([event("allowed_warning")]), 1, "ok"),
        (json!([]), 1, "unknown"), (json!([{"payload":{"type":"result","api_error_status":429}}]), 1, "unknown"),
    ] { assert_eq!(observation(&json!({"data":data}), now)["status"], expected); }
}

#[test]
fn an_own_limit_reads_like_a_refusal_until_it_is_raised() {
    let page = json!({"data":[{"created_at":"2026-12-29T07:00:00Z","payload":{"type":"rate_limit_event","rate_limit_info":{
        "status":"allowed","rateLimitType":"five_hour","resetsAt":10,"unifiedWindows":{
            "five_hour":{"status":"allowed","utilization":0.5,"resetsAt":10},"seven_day":{"status":"allowed","utilization":0.71,"resetsAt":50}}}}}]});
    for (own, status, window, reset) in [
        (None, "ok", "five_hour", 10000), (Some(own_limit::of(51.0, 100.0)), "ok", "five_hour", 10000),
        (Some(own_limit::of(50.0, 100.0)), "limited", "five_hour", 10000), (Some(own_limit::of(50.0, 70.0)), "limited", "seven_day", 50000),
    ] {
        let seen = observe(&page, 1, own);
        assert_eq!((&seen["status"], &seen["window"], &seen["resets_at_ms"]), (&json!(status), &json!(window), &json!(reset)));
        assert_eq!(seen["seen_at"], "2026-12-29T07:00:00Z");
    }
}

/// 29.12, live: the newest hundred events of a working chat held 6,500 characters of words, a tenth of a full cut.
#[tokio::test]
async fn only_a_cold_chat_is_read_back_for_its_cut() {
    use crate::adapters::ahap_dispatch::{Action, Phase, Profile};
    use std::io::{BufRead, BufReader, Write};
    let socket = crate::test_ports::loopback_listener();
    let api = format!("http://{}/v1/sessions/", socket.local_addr().unwrap());
    std::thread::spawn(move || for stream in socket.incoming() {
        let mut stream = stream.unwrap();
        let head: Vec<_> = BufReader::new(&stream).lines().map(Result::unwrap).take_while(|line| !line.is_empty()).collect();
        let said = |text: &str| json!({"payload":{"type":"assistant","message":{"model":"claude-opus-5-6","content":text,
            "usage":{"input_tokens":1,"cache_creation_input_tokens":1,"cache_read_input_tokens":299998}}}});
        // An event weighs about 5 kB there, nearly all of it what the tools gave back.
        let limit: usize = head[0].split("limit=").nth(1).map_or(0, |rest| rest.split(['&', ' ']).next().unwrap().parse().unwrap());
        let tools = json!({"payload":{"type":"user","message":{"content":[{"type":"tool_result","content":"x".repeat(limit * 5000)}]}}});
        let body = if head[0].contains("cursor=older") { json!({"data":[tools, said("the plan")]}) }
            else if head[0].contains("/events") { json!({"data":[said("the last word")],"next_cursor":"older"}) }
            else { json!({"id":"session_ABC","connection_status":"disconnected","last_event_at":"2026-12-29T06:00:00Z",
                "updated_at":"2026-12-29T06:00:00Z","created_at":"2026-12-29T01:00:00Z"}) }.to_string();
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
    });
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("mail"));
    let ctx = crate::application::coordination::mailbox::Context::now("mcp:test".into()).unwrap();
    crate::application::coordination::mailbox::call(&store, "mailbox_join",
        json!({"topic":"t","me":"a","session":"claude-web:session_ABC"}), &ctx).unwrap();
    let input = json!({"jsonrpc":"2.0","id":1,"method":"getSession","params":{"id":"session_ABC","options":{"includeLimit":true}}});
    let profile = Profile::new("claude", &["init", "getSession"]).unwrap();
    let (_, Ok(Action::Invoke(call))) = profile.dispatch(Phase::Ready, input.to_string().as_bytes()) else { panic!() };
    let section = json!({"hand_over":{"share":50,"members":"*"}});
    let web = Web::at(api);
    for (now, whole) in [("2026-12-29T06:10:00Z", false), ("2026-12-29T09:00:00Z", true)] {
        web.observed(&call, "session_ABC", now, &section, Some(store.clone())).await.unwrap();
        let file = std::fs::read_dir(store.root().join(".observations")).unwrap().next().unwrap().unwrap().path();
        let seen: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
        let cut = seen["meta"]["cut"].as_str().unwrap();
        assert_eq!((cut.contains("the last word"), cut.contains("the plan")), (true, whole), "{now}: {seen}");
        assert_eq!(seen["meta"]["contextTokens"], 300000);
    }
}
