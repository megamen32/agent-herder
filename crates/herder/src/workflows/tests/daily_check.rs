use super::*;

const DAY: i64 = 86_400_000;

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

// What the system PATH of exec offers: no python3.11 of its own. The letters are read since a time.
fn python(argv: &[Value]) -> &'static str {
    assert_eq!((&argv[0], &argv[1]), (&json!("bash"), &json!("-c")), "{argv:?}");
    assert!(argv[2].as_str().unwrap().contains("~/.local/bin/python3.11"), "{argv:?}");
    if argv.len() == 7 { "0" } else { "88" }
}

// One morning in the engine of server-100, not in node: what the coordinator gets and what is saved.
fn morning(at: i64, tasks: &Value) -> (Value, Value, String) {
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
                ("mcp", _) => json!({"state": "done", "host_status": [
                    {"host_id": "server-100", "ok": true},
                    {"host_id": "server-44", "ok": true},
                    {"host_id": "server-88", "ok": true}
                ]}),
                ("herder", Some("goal_list")) => json!({"tasks": tasks}),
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
        let (result, letter, saved) = morning(at, &json!([]));
        assert_eq!(result["faults"], json!({}), "{result}");
        assert_eq!((result["date"].as_str(), saved.as_str()), (Some(day), day));
        assert_eq!(letter["nonce"], format!("daily-check:{day}"));
    }
}

#[test]
fn an_item_is_stale_after_a_day_without_a_change() {
    let at = 1_798_437_600_000;
    let (result, ..) = morning(at, &json!([
        {"id": "old", "from": "a", "state": "open", "at": iso(at - DAY)},
        {"id": "fresh", "from": "a", "state": "open", "at": iso(at - DAY + 1)},
        {"id": "closed", "from": "a", "state": "done", "at": iso(at - 9 * DAY)},
    ]));
    assert_eq!(result["faults"], json!({"stale": "1 unchanged for 24h: old"}), "{result}");
}
