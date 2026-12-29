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
fn morning(at: i64, tasks: &Value, refused: bool) -> (Value, Value, String) {
    morning_with_archive(at, tasks, refused, &json!({"host_id": "archive", "ok": true, "state": "ok"}))
}

fn morning_with_archive(at: i64, tasks: &Value, refused: bool, archive: &Value) -> (Value, Value, String) {
    let source = compile_workflow(include_str!("../../../workflows/daily-check.ts")).unwrap();
    let (mut journal, mut letter, mut saved) = (Journal::new(), Value::Null, String::new());
    for _ in 0..90 {
        let calls = match run_step(&source, &journal, &json!({})) {
            StepResult::Completed(value) => return (value, letter, saved),
            StepResult::Suspended(calls) => calls,
            other => panic!("{other:?}"),
        };
        for call in calls {
            let value = match (call.kind.as_str(), call.args["tool"].as_str()) {
                ("now", _) => json!(at),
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
                ("mcp", Some("list_locations")) => json!({"state": "done", "host_status": [
                    {"host_id": "archive", "ok": true, "state": "ok"},
                    {"host_id": "server-100", "ok": true, "state": "ok"},
                    {"host_id": "server-44", "ok": true, "state": "ok"},
                    {"host_id": "server-88", "ok": true, "state": "ok"}
                ]}),
                // The Linux search takes longer than one call: transport continuation
                // and then search_status must refer to the original search.
                ("mcp", Some("search")) if call.args["args"]["bezhands_continue"]["id"] == "q_1" =>
                    json!({"state": "running", "job_id": "mesh-original"}),
                ("mcp", Some("search_status")) => {
                    assert_eq!(call.args["args"]["job_id"], "mesh-original");
                    json!({"state": "done", "partial": refused, "host_status": [
                        {"host_id": "server-100", "ok": !refused, "state": if refused { "partial" } else { "ok" },
                         "error": if refused { json!("index search timed out") } else { Value::Null }},
                        {"host_id": "server-44", "ok": true, "state": "ok"},
                        {"host_id": "server-88", "ok": !refused, "state": if refused { "error" } else { "ok" },
                         "error": if refused { json!("no route") } else { Value::Null }}
                    ]})
                }
                ("mcp", Some("search")) if call.args["args"]["query"] == "localhost" => {
                    assert_eq!(call.args["args"]["hosts"], json!(["server-100", "server-44", "server-88"]));
                    assert_eq!(call.args["args"]["roots"], json!(["/etc"]));
                    assert_eq!(call.args["args"]["path_globs"], json!(["**/hosts"]));
                    json!({"status": "working", "message": "3 hits so far", "next_call": {"name": "exec", "arguments":
                        {"code": r#"return await mcp.call("mcp:shell:server-100:grepmesh", "search", {"bezhands_continue":{"id":"q_1"}})"#}}})
                }
                ("mcp", Some("search")) => {
                    assert_eq!(call.args["args"]["hosts"], json!(["archive"]));
                    assert_eq!(call.args["args"]["query"], "nightly-live-path.ts");
                    json!({"state": "done", "host_status": [archive.clone()]})
                }
                ("herder", Some("session_list")) if call.args["args"]["cost_days"].is_number() => {
                    assert_eq!(call.args["args"]["cost_days"], 7);
                    json!({"jobCosts":{"weekCosts":[1,2,12],"yesterday":[{"title":"buttons","apiUsd":12,"models":{"opus":{"calls":40,"apiUsd":10,"averageOutputTokens":100},"minimax":{"calls":20,"apiUsd":2}}}]}})
                }
                ("herder", Some("workflow_list")) => json!({"workflows": [{"name": "daily-check"}, {"name": "hand-out"}]}),
                // The nightly cron runs away from home: home holds an old trial, codex-local the fresh pass.
                ("herder", Some("discover_instances")) => json!({"instances": [
                    {"instance_ref": "opencode-noticeplace-local"}, {"instance_ref": "codex-local"}]}),
                ("herder", Some("workflow_runs")) if call.args["args"]["name"] == "nightly-live-path" => json!({"runs": [
                    if call.args["args"]["instance_ref"] == "codex-local" {
                        json!({"state": "completed", "updated_at_ms": at, "result": {"check": {"kind": "ok"}}})
                    } else {
                        json!({"state": "completed", "updated_at_ms": at - 2 * DAY, "result": {"check": {"kind": "ok"}}})
                    }]}),
                ("herder", Some("search_sessions")) if refused => {
                    journal.insert(call.key.clone(), JournalValue::Err { ok: false, error: "refused: source_unavailable".into(), rev: 0, issued_rev: 0 });
                    continue;
                }
                ("herder", Some("goal_list")) => json!({"tasks": tasks}),
                ("herder", Some("workflow_runs")) if call.args["args"]["name"] == "daily-check" => {
                    assert_eq!(call.args["args"]["state"], "completed");
                    json!({"runs": []})
                }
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
        let (result, letter, saved) = morning(at, &json!([]), false);
        assert_eq!(result["faults"], json!({}), "{result}");
        assert_eq!((result["date"].as_str(), saved.as_str()), (Some(day), day));
        assert_eq!(letter["nonce"], format!("daily-check:{}", iso(at)));
        assert!(letter["text"].as_str().unwrap().contains("let the cheap model press the buttons itself"));
    }
}

#[test]
fn an_item_is_stale_after_a_day_without_a_change() {
    let at = 1_798_437_600_000;
    let (result, ..) = morning(at, &json!([
        {"id": "old", "from": "a", "state": "open", "at": iso(at - DAY)},
        {"id": "fresh", "from": "a", "state": "open", "at": iso(at - DAY + 1)},
        {"id": "closed", "from": "a", "state": "done", "at": iso(at - 9 * DAY)},
    ]), false);
    assert_eq!(result["faults"], json!({"stale": "1 unchanged for 24h: old"}), "{result}");
}

// Letter 285 of 28.12.2026 made repair work of a wait, of a failure that a newer run had replaced and of a one-off.
#[test]
fn only_what_is_broken_now_becomes_an_item_and_says_what_failed() {
    let at = 1_798_437_600_000;
    let (result, letter, _) = morning(at, &json!([
        {"id": "archive-finished-workers", "from": "a", "state": "blocked", "standing": "waits", "note": "Waits for OpenCode after 2.6.7", "at": iso(at - 2 * DAY)},
    ]), true);
    let faults = result["faults"].as_object().unwrap();
    assert_eq!(faults.keys().collect::<Vec<_>>(), ["failed-daily-check", "failed-hand-out", "meshFailures", "search_sessions"], "{result}");
    assert_eq!(faults["meshFailures"], "meshFailures: server-100 (index search timed out), server-88 (no route)");
    let search = faults["search_sessions"].as_str().unwrap();
    assert!(search.contains(r#"herder search_sessions {"query":"daily-check"} failed twice"#) && search.contains("source_unavailable"), "{search}");
    let text = letter["text"].as_str().unwrap();
    assert!(text.contains("waiting: archive-finished-workers (Waits for OpenCode after 2.6.7)"), "{text}");
    assert!(text.contains("undelivered: 2 (yesterday —)") && text.contains("GrepMesh out of time on server-100 (index search timed out)"), "{text}");
}

// The archive found its 3 matches and stopped at the limit, skipping oversized bodies by policy.
// Letter of 29.12.2026 filed this as meshFailures; a full answer is a note about coverage, not a fault.
#[test]
fn an_archive_answer_filled_to_the_limit_is_a_note_not_a_fault() {
    let at = 1_798_437_600_000;
    let (result, letter, _) = morning_with_archive(at, &json!([]), false,
        &json!({"host_id": "archive", "ok": false, "state": "partial", "error": "Hit limit reached; oversized bodies not searched"}));
    assert_eq!(result["faults"], json!({}), "{result}");
    assert_eq!((result["metrics"]["meshFailures"].as_u64(), result["metrics"]["meshBounded"].as_u64()), (Some(0), Some(1)));
    let text = letter["text"].as_str().unwrap();
    assert!(text.contains("faults: none"), "{text}");
    assert!(text.contains("GrepMesh found enough and skipped oversized bodies on archive (Hit limit reached; oversized bodies not searched)"), "{text}");
}

// A deadline stops the search before the answer is full: oversized bodies were never looked at,
// so the host stays a fault and the note still says what is missing.
#[test]
fn an_archive_search_that_ran_out_of_time_stays_a_fault() {
    let at = 1_798_437_600_000;
    let (result, letter, _) = morning_with_archive(at, &json!([]), false,
        &json!({"host_id": "archive", "ok": false, "state": "partial", "error": "Global cloud text deadline; oversized bodies not searched"}));
    assert_eq!(result["faults"]["meshFailures"], "meshFailures: archive (Global cloud text deadline; oversized bodies not searched)");
    assert!(letter["text"].as_str().unwrap().contains("GrepMesh out of time on archive (Global cloud text deadline; oversized bodies not searched)"), "{letter}");
}
