use super::*;

const DAY: i64 = 86_400_000;

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

// What the system PATH of exec offers: no python3.11 of its own. The letters are read since a time.
fn python(argv: &[Value]) -> &'static str {
    assert_eq!((&argv[0], &argv[1]), (&json!("bash"), &json!("-c")), "{argv:?}");
    assert!(argv[2].as_str().unwrap().contains("~/.local/bin/python3.11"), "{argv:?}");
    if argv.len() == 7 { r#"{"failed":{"cloud_session_archived":2},"unconfirmed":9}"# } else { "88" }
}

fn failed(id: &str, name: &str, at: i64) -> Value {
    json!({"id": id, "state": "failed", "created_at_ms": at - 180_000, "updated_at_ms": at - 120_000, "metadata": {"workflow_name": name}})
}

// One morning in the engine of server-100, not in node: what the coordinator gets and what is saved.
fn morning(at: i64, tasks: &Value, refused: bool, costs: bool) -> (Value, Value, String) {
    let source = compile_workflow(include_str!("../../../workflows/daily-check.ts")).unwrap();
    let (mut journal, mut letter, mut saved) = (Journal::new(), Value::Null, String::new());
    for _ in 0..60 {
        let calls = match run_step(&source, &journal, &json!({})) {
            StepResult::Completed(value) => return (value, letter, saved),
            StepResult::Suspended(calls) => calls,
            other => panic!("{other:?}"),
        };
        for call in calls {
            let value = match (call.kind.as_str(), call.args["tool"].as_str()) {
                ("now", _) => json!(at),
                ("state.get", _) if costs && call.args["key"] == "jobCostSettings" => json!({"manyCalls":30,"smallOutputMedian":300,"dearShare":0.5,"outlierMultiplier":5,"planWeekShare":1,"maxJobs":3}),
                ("state.get", _) => Value::Null,
                ("state.set", _) => {
                    saved = call.args["key"].as_str().unwrap().to_owned();
                    json!({"revision": 1})
                }
                ("exec", _) => {
                    let argv = call.args["argv"].as_array().unwrap();
                    assert_eq!(call.args["timeoutMs"], Value::Null, "a busy engine starts a process late: {argv:?}");
                    let stdout = if argv[0] == "ps" { "2.5 1024 3600" } else { python(argv) };
                    json!({"exitCode": 0, "stdout": stdout, "truncated": false})
                }
                ("sleep", _) => Value::Null,
                // The search takes longer than one call: its answer is fetched under the id of the first.
                ("mcp", _) if call.args["args"]["bezhands_continue"]["id"] == "q_1" => json!({"state": "done", "host_status": [{"host_id": "archive", "ok": true, "state": "ok", "error": null},
                    {"host_id": "server-100", "ok": false, "state": "partial", "error": "index search timed out"},
                    {"host_id": "server-88", "ok": !refused, "state": if refused { "error" } else { "ok" }, "error": if refused { json!("no route") } else { Value::Null }}]}),
                ("mcp", _) => json!({"status": "working", "message": "3 hits so far", "next_call": {"name": "exec", "arguments":
                    {"code": r#"return await mcp.call("mcp:shell:server-100:grepmesh", "search", {"bezhands_continue":{"id":"q_1"}})"#}}}),
                ("herder", Some("workflow_list")) => json!({"workflows": [{"name": "daily-check"}, {"name": "hand-out"}]}),
                ("herder", Some("search_sessions")) if refused => {
                    journal.insert(call.key.clone(), JournalValue::Err { ok: false, error: "refused: source_unavailable".into(), rev: 0, issued_rev: 0 });
                    continue;
                }
                ("herder", Some("goal_list")) => json!({"tasks": tasks}),
                ("herder", Some("session_list")) if costs => json!({"jobCosts":{"jobs":[
                    {"id":"opus-presses-minimax-buttons","yesterdayUsd":12,"weekUsd":12,"medianJobUsd7d":4,"planWeekPercent":2,"models":{"anthropic/opus":{"calls":40,"medianOutputTokens":200,"apiUsd":8},"minimax/m1":{"calls":60,"medianOutputTokens":500,"apiUsd":4}}},
                    {"id":"dear-normal","yesterdayUsd":2,"weekUsd":3,"medianJobUsd7d":4,"planWeekPercent":0.2,"models":{"anthropic/opus":{"calls":35,"medianOutputTokens":800,"apiUsd":2}}},
                    {"id":"normal","yesterdayUsd":1,"weekUsd":1,"medianJobUsd7d":4,"planWeekPercent":0.1,"models":{"minimax/m1":{"calls":2,"medianOutputTokens":90,"apiUsd":1}}}
                ]}}),
                ("herder", Some("workflow_runs")) if call.args["args"]["name"] == "daily-check" => json!({"runs": [{"id": "job-now", "state": "running", "created_at_ms": at - 1000}]}),
                ("herder", Some("workflow_runs")) if call.args["args"]["name"] == "hand-out" => json!({"runs": [failed("job-3", "hand-out", at)]}),
                ("herder", Some("workflow_runs")) if call.args["args"]["state"] == "failed" && refused => json!({"runs":
                    [failed("job-1", "daily-check", at), failed("job-2", "gone-one-off", at), failed("job-3", "hand-out", at)]}),
                ("herder", Some("workflow_runs")) if call.args["args"]["name"].is_string() =>
                    json!({"runs": [{"state": "completed", "updated_at_ms": at, "metadata": {}, "result": {"check": {"kind": "ok"}}}]}),
                ("herder", Some("workflow_runs")) => json!({"runs": []}),
                ("herder", Some("mailbox_post")) => {
                    letter = call.args["args"].clone();
                    json!({})
                }
                ("herder", _) => json!({}),
                other => panic!("{other:?}: {}", call.args),
            };
            add(&mut journal, &call.key, value);
        }
    }
    panic!("the morning never ended");
}

#[test]
fn a_good_morning_runs_in_the_engine_and_is_filed_under_its_moscow_day() {
    for (at, day) in [
        ("2026-12-28T06:00:00Z", "2026-12-28"),
        ("2026-12-31T20:59:59Z", "2026-12-31"),
        ("2026-12-31T21:00:00Z", "2027-01-01"),
        ("2028-02-29T06:00:00Z", "2028-02-29"),
        ("2028-03-01T06:00:00Z", "2028-03-01"),
    ] {
        let at = chrono::DateTime::parse_from_rfc3339(at).unwrap().timestamp_millis();
        let (result, letter, saved) = morning(at, &json!([]), false, false);
        assert_eq!(result["faults"], json!({}), "{result}");
        assert_eq!((result["date"].as_str(), saved.as_str()), (Some(day), day));
        assert_eq!(letter["nonce"], format!("daily-check:{}", iso(at)));
    }
}

#[test]
fn an_item_is_stale_after_a_day_without_a_change() {
    let at = 1_798_437_600_000;
    let (result, ..) = morning(at, &json!([
        {"id": "old", "from": "a", "state": "open", "at": iso(at - DAY)},
        {"id": "fresh", "from": "a", "state": "open", "at": iso(at - DAY + 1)},
        {"id": "closed", "from": "a", "state": "done", "at": iso(at - 9 * DAY)},
    ]), false, false);
    assert_eq!(result["faults"], json!({"stale": "1 unchanged for 24h: old"}), "{result}");
}

// Letter 285 of 28.12.2026 made repair work of a wait, of a failure that a newer run had replaced and of a one-off.
#[test]
fn only_what_is_broken_now_becomes_an_item_and_says_what_failed() {
    let at = 1_798_437_600_000;
    let (result, letter, _) = morning(at, &json!([
        {"id": "archive-finished-workers", "from": "a", "state": "blocked", "note": "Waits for OpenCode after 2.6.7", "at": iso(at - 2 * DAY)},
    ]), true, false);
    let faults = result["faults"].as_object().unwrap();
    assert_eq!(faults.keys().collect::<Vec<_>>(), ["failed-hand-out", "meshFailures", "search_sessions"], "{result}");
    assert_eq!(faults["meshFailures"], "meshFailures: server-88 (no route)");
    let search = faults["search_sessions"].as_str().unwrap();
    assert!(search.contains(r#"herder search_sessions {"query":"daily-check"} failed twice"#) && search.contains("source_unavailable"), "{search}");
    let text = letter["text"].as_str().unwrap();
    assert!(text.contains("waiting: archive-finished-workers (Waits for OpenCode after 2.6.7)"), "{text}");
    assert!(text.contains("undelivered: 2 (yesterday —)") && text.contains("GrepMesh out of time on server-100 (index search timed out)"), "{text}");
}
#[test]
fn daily_letter_names_the_expensive_button_pressing_job_only() {
    let at = 1_798_437_600_000;
    let (_, letter, _) = morning(at, &json!([]), false, true);
    let text = letter["text"].as_str().unwrap();
    assert!(text.contains("opus-presses-minimax-buttons") && text.contains("let the cheap model press the buttons itself"), "{text}");
    assert!(!text.contains("dear-normal") && !text.contains("normal:"), "{text}");
}
