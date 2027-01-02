use super::*;

const DAY: i64 = 86_400_000;

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

// What the system PATH of exec offers: no python3.11 of its own. The letters are read since a time;
// `border` is what the mail border journal counts.
fn python(argv: &[Value], border: &Value) -> String {
    assert_eq!((&argv[0], &argv[1]), (&json!("bash"), &json!("-c")), "{argv:?}");
    assert!(argv[2].as_str().unwrap().contains("~/.local/bin/python3.11"), "{argv:?}");
    if argv.len() != 7 {
        return "88".into();
    }
    // The journal of what the mail border could not tell; then the wake lines.
    if argv[5].as_str().unwrap().contains("mail-border") {
        return border.to_string();
    }
    r#"{"failed":{"cloud_session_archived":2},"unconfirmed":9}"#.into()
}

fn failed(id: &str, name: &str, at: i64) -> Value {
    json!({"id": id, "state": "failed", "created_at_ms": at - 180_000, "updated_at_ms": at - 120_000, "metadata": {"workflow_name": name}})
}

// One morning in the engine of server-100, not in node: what the coordinator gets and what is saved.
fn morning(at: i64, tasks: &Value, refused: bool) -> (Value, Value, String) {
    morning_with_archive(at, tasks, refused, &json!({"host_id": "archive", "ok": true, "state": "ok"}))
}

fn morning_with_archive(at: i64, tasks: &Value, refused: bool, archive: &Value) -> (Value, Value, String) {
    morning_using_reads(at, tasks, refused, archive, None, &border_counts(0, 0, 0))
}

// `border` is what the mail border journal counts.
fn morning_using_reads(
    at: i64,
    tasks: &Value,
    refused: bool,
    archive: &Value,
    store: Option<(&WorkflowApplication, &Path, &str)>,
    border: &Value,
) -> (Value, Value, String) {
    let source = compile_workflow(include_str!("../../../workflows/daily-check.ts")).unwrap();
    let (mut journal, mut letter, mut saved) = (Journal::new(), Value::Null, String::new());
    let mut cost_reads = 0;
    for _ in 0..150 {
        let calls = match run_step(&source, &journal, &json!({})) {
            StepResult::Completed(value) => {
                if let Some((app, database, id)) = store {
                    let (_, metadata) = app.snapshot(id, &source, &journal, &[], &Value::Null, None, None);
                    assert!(app.record(id, JobState::Completed, None, Some(value.clone()), metadata));
                    check_size(database, id);
                }
                return (value, letter, saved);
            }
            StepResult::Suspended(calls) => {
                if let Some((app, database, id)) = store {
                    let (result, metadata) = app.snapshot(id, &source, &journal, &[], &Value::Null, Some((&calls, None)), None);
                    assert!(app.record(id, JobState::Running, None, Some(result), metadata));
                    check_size(database, id);
                }
                calls
            }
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
                    let stdout = if argv[0] == "ps" { "2.5 1024 3600".to_owned() } else { python(argv, border) };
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
                    cost_reads += 1;
                    let jobs = if store.is_some() {
                        json!([{"missing": if cost_reads < 11 { vec!["partial: more records pending"] } else { vec![] },
                                "unused": "c".repeat(150_000)}])
                    } else { json!([]) };
                    json!({"jobCosts":{"jobs":jobs,"weekCosts":[1,2,12],"yesterday":[{"title":"buttons","apiUsd":12,"models":{"opus":{"calls":40,"apiUsd":10,"averageOutputTokens":100},"minimax":{"calls":20,"apiUsd":2}}}]}})
                }
                ("herder", Some("workflow_list")) => json!({"workflows": [{"name": "daily-check"}, {"name": "hand-out"}]}),
                ("herder", Some("discover_instances")) => json!({"instances": [
                    {"instance_ref": "opencode-noticeplace-local"}, {"instance_ref": "codex-local"}]}),
                ("herder", Some("workflow_runs")) if call.args["args"]["name"] == "nightly-live-path" => {
                    assert_eq!(call.args["args"]["view"], "verdict");
                    assert_eq!(call.args["args"]["updated_since_ms"], at - DAY);
                    if call.args["args"]["instance_ref"] == "codex-local" {
                        json!({"runs":[{"state":"completed","updated_at_ms":at,"result":{"check":{"kind":"ok"}}}]})
                    } else { json!({"runs":[]}) }
                }
                ("herder", Some("search_sessions")) if refused => {
                    journal.insert(call.key.clone(), JournalValue::Err { ok: false, error: "refused: source_unavailable".into(), rev: 0, issued_rev: 0 });
                    continue;
                }
                ("herder", Some("goal_list")) => {
                    assert_eq!(call.args["args"]["all"], true);
                    json!({"tasks": tasks})
                }
                // The last completed memory tidy run is read in full for its projects, not as a replacement lookup.
                ("herder", Some("workflow_runs")) if call.args["args"]["name"] == "memory-tidy-daily" => {
                    let query = &call.args["args"];
                    assert_eq!(query["state"], "completed");
                    assert_eq!(query["limit"], 1);
                    json!({"runs": []})
                }
                ("herder", Some("workflow_runs")) if call.args["args"]["name"].is_string() => {
                    let query = &call.args["args"];
                    assert_eq!(query["view"], "summary");
                    assert_eq!(query["limit"], 1);
                    assert_eq!(query["newest_by_creation"], true);
                    if query["name"] == "daily-check" {
                        assert_eq!(query["state"], "completed");
                        assert_eq!(query["created_since_ms"], at - 120_000 + 1);
                    } else {
                        assert_eq!(query["name"], "hand-out", "one-offs need no replacement lookup");
                        assert_eq!(query["created_since_ms"], at - 180_000 + 1);
                    }
                    json!({"runs": []})
                }
                ("herder", Some("workflow_runs")) => {
                    let query = &call.args["args"];
                    assert_eq!(query["view"], "summary");
                    assert_eq!(query["updated_since_ms"], at - DAY);
                    if query["state"] == "failed" && refused {
                        json!({"runs":[failed("job-1", "daily-check", at), failed("job-2", "gone-one-off", at),
                             failed("job-3", "hand-out", at), failed("job-4", "hand-out", at)]})
                    } else {
                        if query["state"] != "failed" {
                            assert_eq!(query["updated_until_ms"], at - 3_600_000);
                        }
                        json!({"runs":[]})
                    }
                }
                ("herder", Some("mailbox_post")) => {
                    letter = call.args["args"].clone();
                    json!({})
                }
                ("herder", _) if store.is_some() && call.args.get("select").is_some() =>
                    json!({"unused": "s".repeat(150_000)}),
                ("herder", _) => json!({}),
                other => panic!("{other:?}: {}", call.args),
            };
            let value = match call.args.get("select") {
                Some(select) => crate::workflows::read_selection::select_result(value, select),
                None => value,
            };
            add(&mut journal, &call.key, value);
        }
    }
    panic!("the morning never ended");
}

fn check_size(database: &Path, id: &str) -> usize {
    let bytes = super::journal_store::persisted_run(database, id).len();
    assert!(bytes < 1_000_000, "daily-check run file: {bytes} bytes");
    bytes
}

#[test]
fn daily_check_run_file_stays_under_one_megabyte_with_large_reads() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("owner.db");
    let app = WorkflowApplication::open(&database).unwrap();
    let job = app.jobs.start("workflow", "daily-check:record-size", None).unwrap();
    let tasks = json!([{"id":"test","state":"done","text":"z".repeat(600_000)}]);
    let archive = json!({"host_id": "archive", "ok": true, "state": "ok"});
    let (result, _, _) = morning_using_reads(1_798_437_600_000, &tasks, true, &archive, Some((&app, &database, &job.id)), &border_counts(0, 0, 0));
    assert_eq!(result["metrics"]["failed"], 4);
    let bytes = check_size(&database, &job.id);
    eprintln!("daily-check run file: {bytes} bytes");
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
        {"id": "old", "from": "a", "state": "open", "standing": "free", "at": iso(at - DAY), "after": ["closed"]},
        {"id": "fresh", "from": "a", "state": "open", "at": iso(at - DAY + 1)},
        {"id": "closed", "from": "a", "state": "done", "at": iso(at - 9 * DAY)},
        {"id": "waiting-for-input", "from": "a", "state": "open", "standing": "after", "at": iso(at - 2 * DAY)},
        {"id": "scheduled", "from": "a", "state": "open", "standing": "later", "at": iso(at - 2 * DAY)},
        {"id": "just-released", "from": "a", "state": "open", "standing": "free", "at": iso(at - 2 * DAY), "after": [" CLOSED-NOW "]},
        {"id": "closed-now", "from": "a", "state": "cancelled", "at": iso(at - DAY + 1)},
        {"id": "stale-active", "from": "a", "state": "active", "standing": "free", "at": iso(at - DAY), "after": ["closed-now"]},
    ]), false);
    assert_eq!(result["metrics"]["stale"], 2, "{result}");
    assert_eq!(result["faults"], json!({"stale": "2 unchanged for 24h: old, stale-active"}), "{result}");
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

// so the host stays a fault and the note still says what is missing.
#[test]
fn an_archive_search_that_ran_out_of_time_stays_a_fault() {
    let at = 1_798_437_600_000;
    let (result, letter, _) = morning_with_archive(at, &json!([]), false,
        &json!({"host_id": "archive", "ok": false, "state": "partial", "error": "Global cloud text deadline; oversized bodies not searched"}));
    assert_eq!(result["faults"]["meshFailures"], "meshFailures: archive (Global cloud text deadline; oversized bodies not searched)");
    assert!(letter["text"].as_str().unwrap().contains("GrepMesh out of time on archive (Global cloud text deadline; oversized bodies not searched)"), "{letter}");
}

// A member herder knows no account or model of is herder's own fault: counted and filed, gone when a repair ends the cases.
#[test]
fn a_letter_held_for_an_unknown_member_is_counted_and_filed() {
    let at = 1_798_437_600_000;
    let archive = json!({"host_id": "archive", "ok": true, "state": "ok"});
    let (result, letter, _) = morning_using_reads(at, &json!([]), false, &archive, None, &border_counts(2, 0, 0));
    assert_eq!(result["faults"], json!({"mailBorder": "mailBorder: 2 journal records; unknown recipient account or model: 2 (stranger (2)); unknown sender project: 0; unclassified: 0"}), "{result}");
    assert!(letter["text"].as_str().unwrap().contains("mailBorder: 2 (yesterday —)"), "{letter}");
    let (repaired, _, _) = morning_using_reads(at, &json!([]), false, &archive, None, &border_counts(0, 0, 0));
    assert_eq!(repaired["faults"], json!({}), "{repaired}");
}

fn border_counts(recipient: usize, sender: usize, unknown: usize) -> Value {
    let members = if recipient == 0 {
        json!([])
    } else {
        json!([["stranger", recipient]])
    };
    json!({"count": recipient + sender + unknown, "recipientRecords": recipient,
        "senderProjectRecords": sender, "unclassifiedRecords": unknown, "members": members})
}

#[test]
fn sender_project_faults_are_not_reported_as_unknown_recipients() {
    let at = 1_798_437_600_000;
    let archive = json!({"host_id": "archive", "ok": true, "state": "ok"});
    let (result, letter, _) = morning_using_reads(
        at, &json!([]), false, &archive, None, &border_counts(2, 3, 1),
    );
    assert_eq!(result["metrics"]["mailBorder"], 6, "{result}");
    assert_eq!(result["metrics"]["mailBorderRecipients"], 2, "{result}");
    assert_eq!(result["metrics"]["mailBorderSenderProject"], 3, "{result}");
    assert_eq!(result["metrics"]["mailBorderUnclassified"], 1, "{result}");
    assert_eq!(result["faults"], json!({
        "mailBorder": "mailBorder: 6 journal records; unknown recipient account or model: 2 (stranger (2)); unknown sender project: 3; unclassified: 1"
    }), "{result}");
    let text = letter["text"].as_str().unwrap();
    assert!(text.contains("mailBorder: 6 (yesterday —)"), "{text}");
    assert!(text.contains("unknown sender project: 3"), "{text}");
}
