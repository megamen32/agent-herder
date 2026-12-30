use super::*;
use serde_json::json;

#[test]
fn plan_answers_become_observations_and_unreadable_ones_nothing() {
    let plans = json!([
        {"provider":"codex","accounts":[
            {"backend_id":"key-a","state":"reported","plan_type":"Pro","windows":[
                {"window":"primary_window","used_percent":3,"reset_at":1000,"limit_window_seconds":18000},
                {"window":"secondary_window","used_percent":41,"reset_at":9000,"limit_window_seconds":604800}]},
            {"backend_id":"key-b","state":"unknown","error_class":"auth","windows":[]},
            {"backend_id":"key-c","state":"reported","windows":[{"window":"primary_window","used_percent":null}]}]},
        {"provider":"minimax","state":"reported","plan_type":"Plus","windows":[{"window":"weekly","used_percent":7,"reset_at":5}]},
        {"provider":"glm","state":"unknown","error_class":"provider_http_error","windows":[{"window":"x","used_percent":1}]}
    ]);
    let seen = plan_observations(&plans, 42);
    let brief: Vec<_> = seen.iter().map(|o| (o.account.as_str(), o.window.as_str(), o.period_s, o.reset_at, o.percent, o.plan.as_str(), o.at_ms)).collect();
    assert_eq!(
        brief,
        [
            ("codex:key-a", "primary_window", 18000, 1000, 3., "Pro", 42),
            ("codex:key-a", "secondary_window", 604800, 9000, 41., "Pro", 42),
            ("minimax:minimax", "weekly", 604800, 5, 7., "Plus", 42),
        ]
    );
    assert!(plan_observations(&json!({"error":"no answer"}), 1).is_empty());
}

fn token_count(at: &str, total: u64, input: u64, cached: u64, output: u64, limits: Value) -> Value {
    json!({"timestamp":at,"type":"event_msg","payload":{"type":"token_count","rate_limits":limits,
        "info":{"total_token_usage":{"total_tokens":total},
                "last_token_usage":{"input_tokens":input,"cached_input_tokens":cached,"output_tokens":output}}}})
}

fn weekly(percent: f64, reset: i64) -> Value {
    json!({"primary":{"used_percent":percent,"window_minutes":10080,"resets_at":reset},"secondary":null,"plan_type":"pro"})
}

#[test]
fn rollout_lines_give_exact_percent_and_tokens_once() {
    let mut file = CodexFile::default();
    let context = json!({"type":"turn_context","payload":{"model":"gpt-6.2-sol","effort":"low"}});
    assert_eq!(codex_line(&mut file, &context, 0), (vec![], None));
    // The first count of a session comes without limits and without a model change.
    let (looks, spent) = codex_line(&mut file, &token_count("2026-12-28T19:00:00Z", 10, 10, 8, 4, Value::Null), 0);
    assert!(looks.is_empty());
    assert_eq!(spent.unwrap().account, "codex@unknown");

    let (looks, spent) = codex_line(&mut file, &token_count("2026-12-28T19:00:30.500Z", 30, 15, 5, 5, weekly(32., 1_799_020_972)), 0);
    assert_eq!(looks.len(), 1);
    let look = &looks[0];
    assert_eq!((look.account.as_str(), look.window.as_str(), look.period_s, look.percent, look.plan.as_str()), ("codex@1799020972", "primary", 604_800, 32., "pro"));
    let spent = spent.unwrap();
    assert_eq!(spent.minute_ms, chrono::DateTime::parse_from_rfc3339("2026-12-28T19:00:00Z").unwrap().timestamp_millis());
    assert_eq!((spent.model.as_str(), spent.effort.as_str(), spent.tokens), ("gpt-6.2-sol", "low", [10, 5, 5, 0]));

    // A repeated total is the same request again.
    let (_, again) = codex_line(&mut file, &token_count("2026-12-28T19:00:31Z", 30, 15, 5, 5, weekly(32., 1_799_020_972)), 0);
    assert_eq!(again, None);
    // Lines older than the backfill edge only move the state.
    let since = chrono::DateTime::parse_from_rfc3339("2026-12-29T00:00:00Z").unwrap().timestamp_millis();
    let (looks, spent) = codex_line(&mut file, &token_count("2026-12-28T19:01:00Z", 40, 1, 0, 1, weekly(33., 1_799_020_973)), since);
    assert!(looks.is_empty() && spent.is_none());
    assert_eq!((file.total, file.reset_at), (Some(40), Some(1_799_020_973)));
}

#[test]
fn claude_lines_count_each_answer_once() {
    let line = |id: &str, model: &str| json!({"type":"assistant","timestamp":"2026-12-29T03:48:30.197Z",
        "message":{"id":id,"model":model,"usage":{"input_tokens":2,"output_tokens":734,"cache_read_input_tokens":93495,"cache_creation_input_tokens":1403}}});
    let mut file = ClaudeFile::default();
    let spent = claude_line(&mut file, &line("msg_1", "claude-sonnet-5-5"), "claude:.claude", 0).unwrap();
    assert_eq!((spent.account.as_str(), spent.model.as_str(), spent.tokens), ("claude:.claude", "claude-sonnet-5-5", [2, 734, 93495, 1403]));
    assert_eq!(claude_line(&mut file, &line("msg_1", "claude-sonnet-5-5"), "claude:.claude", 0), None);
    assert_eq!(claude_line(&mut file, &line("msg_2", "<synthetic>"), "claude:.claude", 0), None);
    assert_eq!(claude_line(&mut file, &json!({"type":"user","message":{"id":"msg_3"}}), "claude:.claude", 0), None);
    assert!(claude_line(&mut file, &line("msg_4", "claude-opus-5-5"), "claude:.claude", 0).is_some());
}

#[test]
fn opencode_messages_count_when_finished() {
    let message = |completed: Value| json!({"time":{"created":1_000,"completed":completed},
        "model":{"id":"night","providerID":"opencodex","variant":"high"},
        "tokens":{"input":543,"output":206,"reasoning":10,"cache":{"read":54737,"write":3}}});
    let route = |model: &str| {
        assert_eq!(model, "opencodex/night#high");
        Route { account: "opencode:opencodex:main".into(), model: "gpt-6.3-astra".into(), effort: "high".into() }
    };
    assert_eq!(opencode_message(&message(Value::Null), route), None);
    let spent = opencode_message(&message(json!(125_000)), route).unwrap();
    assert_eq!(
        spent,
        Spent { account: "opencode:opencodex:main".into(), model: "gpt-6.3-astra".into(), effort: "high".into(), minute_ms: 120_000, tokens: [543, 216, 54737, 3] }
    );
    let plain = json!({"model":{"id":"a","providerID":"p","variant":"default"}});
    assert_eq!(opencode_model(&plain).as_deref(), Some("p/a"));
}

#[test]
fn the_opencode_cursor_waits_for_unfinished_messages_but_not_forever() {
    let now = 100 * 3_600_000;
    let old = now - 3_600_000;
    for (name, rows, expected) in [
        ("nothing new", vec![], old),
        ("all finished", vec![(old + 5, true), (old + 9, true)], old + 9),
        ("one unfinished", vec![(old + 5, true), (old + 7, false), (old + 9, true)], old + 7),
    ] {
        assert_eq!(opencode_cursor(old, &rows, now), expected, "{name}");
    }
    let ancient = now - 30 * 3_600_000;
    assert_eq!(opencode_cursor(ancient, &[(ancient + 1, false)], now), now - UNFINISHED_MS, "abandoned");
}
