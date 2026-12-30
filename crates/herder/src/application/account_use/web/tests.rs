use super::*;
use serde_json::json;

fn evt(at: &str, payload: Value) -> Value {
    json!({"event_id": "evt_1", "created_at":at, "payload":payload})
}

#[test]
fn only_explicitly_unprotected_joined_projects_are_admitted() {
    assert!(project_id(&json!({"id":"chan_ABC","template":"","device_protected":false})).is_some());
    for row in [
        json!({"id":"chan_ABC","template":"","device_protected":true}),
        json!({"id":"chan_ABC","template":"","device_protected":false,"device_protected_at":"2026-12-30"}),
        json!({"id":"chan_ABC","template":""}),
        json!({"id":"chan_ABC","template":"aibo","device_protected":false}),
        json!({"id":"../sessions","template":"","device_protected":false}),
    ] {
        assert_eq!(project_id(&row), None);
    }
}

#[test]
fn events_are_projected_to_ids_and_counts_before_persistence() {
    let call = |out| {
        evt(
            "2026-12-30T09:00:00Z",
            json!({"type":"assistant","message":{
        "id":"msg_1","model":"claude-sonnet-5","content":"never save this",
        "usage":{"input_tokens":7,"output_tokens":out,"cache_read_input_tokens":1000}}}),
        )
    };
    let result = evt(
        "2026-12-30T09:00:00.500Z",
        json!({"type":"result","result":"never save this",
        "usage":{"output_tokens":80},"modelUsage":{"claude-sonnet-5":{"outputTokens":99000}}}),
    );
    let start = timestamp(&call(0)["created_at"]).unwrap();
    let mut thread = Thread::new("chan_ABC".into(), start);
    assert_eq!(
        thread.read_page(&[result.clone(), call(8), call(2)], start, start + 500),
        Ok(false)
    );
    assert_eq!(
        thread.read_page(&[result, call(4)], start, start + 500),
        Ok(false)
    );
    let call = &thread.calls["msg_1"];
    assert_eq!(call.tokens, [7, 8, 1000, 0]);
    assert_eq!(thread.results.values().map(|r| r.output).sum::<u64>(), 80);
    assert!(
        !serde_json::to_string(&thread)
            .unwrap()
            .contains("never save this")
    );
}

#[test]
fn the_saved_high_water_mark_and_retention_bound_each_pass() {
    let start = 1_798_621_200_000; // 2026-12-30T09:00:00Z
    let old = evt(
        "2026-12-30T09:00:00Z",
        json!({"type":"result","usage":{"output_tokens":1}}),
    );
    let new = evt(
        "2026-12-30T09:00:00.001Z",
        json!({"type":"result","usage":{"output_tokens":2}}),
    );
    let mut thread = Thread::new("chan_ABC".into(), start - WEEK_MS);
    thread.through = Some(start);
    let lower = thread.lower(start + 1 - WEEK_MS);
    assert_eq!(lower, start + 1);
    assert_eq!(thread.read_page(&[new, old], lower, start + 1), Ok(true));
    assert_eq!(thread.results.values().map(|r| r.output).sum::<u64>(), 2);
    thread.prune(start + 2);
    assert!(thread.results.is_empty());
}

#[test]
fn reports_name_only_the_five_most_expensive_sessions_and_keep_result_output_separate() {
    let now = 9 * WEEK_MS;
    let mut account = Account::default();
    for n in 1..=6 {
        let mut thread = Thread::new("chan_ABC".into(), now - WEEK_MS);
        thread.through = Some(now);
        thread.calls.insert(
            "msg_1".into(),
            Call {
                at: now,
                model: "claude-opus-5".into(),
                tokens: [0, 1, 0, n * 1000],
            },
        );
        thread.results.insert(
            "evt_1".into(),
            ResultUsage {
                at: now,
                output: 123,
            },
        );
        account.threads.insert(format!("session_{n}"), thread);
    }
    account.attempted = Some(now);
    let report = report::usage(&account, now - WEEK_MS, now, None, 5, true);
    assert_eq!(report["sessionsTotal"], 6);
    let rows = report["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 5);
    assert_eq!(rows[0]["session"], "session_6");
    assert_eq!(rows[4]["session"], "session_2");
    assert_eq!(report["counted"]["resultOutputTokens"], 738);
    assert_eq!(report["counted"]["assistantStartOutputTokens"], 6);
    assert_eq!(report["hours"][0]["cacheCreationInputTokens"], 21_000);
    assert!(report["notes"].to_string().contains("Duet"));
    assert!(report["limit"].is_null());
}

#[test]
fn hourly_gate_uses_the_attempt_not_a_successful_result() {
    assert!(due(None, HOUR_MS));
    assert!(!due(Some(10), 10 + HOUR_MS - 1));
    assert!(due(Some(10), 10 + HOUR_MS));
}

#[test]
fn duplicate_result_events_keep_the_highest_per_event_usage() {
    let start = 1_798_621_200_000;
    let lower = evt(
        "2026-12-30T09:00:00.000Z",
        json!({"type":"result","usage":{"output_tokens":20}}),
    );
    let higher = evt(
        "2026-12-30T09:00:00.001Z",
        json!({"type":"result","usage":{"output_tokens":80}}),
    );
    let mut thread = Thread::new("chan_ABC".into(), start);
    assert_eq!(thread.read_page(&[higher, lower], start, start + 1), Ok(false));
    assert_eq!(thread.results.values().map(|r| r.output).sum::<u64>(), 80);
}

#[test]
fn duplicate_equal_usage_keeps_the_latest_timestamp_independent_of_input_order() {
    let start = 1_798_621_200_000;
    let earlier = evt(
        "2026-12-30T09:00:00.000Z",
        json!({"type":"result","usage":{"output_tokens":80}}),
    );
    let later = evt(
        "2026-12-30T09:00:00.001Z",
        json!({"type":"result","usage":{"output_tokens":80}}),
    );
    let mut thread = Thread::new("chan_ABC".into(), start);
    assert_eq!(thread.read_page(&[later, earlier], start, start + 1), Ok(false));
    assert_eq!(thread.results["evt_1"].at, start + 1);
    let mut reversed = Thread::new("chan_ABC".into(), start);
    assert_eq!(reversed.read_page(&[earlier, later], start, start + 1), Ok(false));
    assert_eq!(reversed.results["evt_1"].at, start + 1);
}

#[test]
fn zero_result_output_is_retained_as_a_valid_sample() {
    let start = 1_798_621_200_000;
    let zero = evt(
        "2026-12-30T09:00:00.000Z",
        json!({"type":"result","usage":{"output_tokens":0}}),
    );
    let mut thread = Thread::new("chan_ABC".into(), start);
    assert_eq!(thread.read_page(&[zero], start, start + 1), Ok(false));
    assert_eq!(thread.results["evt_1"].output, 0);
}
