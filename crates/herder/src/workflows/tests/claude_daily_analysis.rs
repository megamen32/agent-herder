use super::*;

const SOURCE: &str = include_str!("../../../workflows/claude-daily-analysis.ts");
const AT: i64 = 1_798_783_200_000; // 2027-01-01T06:00:00Z

fn at_ms() -> i64 {
    chrono::DateTime::parse_from_rfc3339("2027-01-01T06:00:00Z").unwrap().timestamp_millis()
}

fn fail(journal: &mut Journal, call_key: &str, message: &str) {
    journal.insert(call_key.into(), JournalValue::Err {
        ok: false,
        error: format!("workflow_ask:{}", json!({"action": "fail", "error": message, "unsent": false, "busy": false})),
        rev: 0,
        issued_rev: 0,
    });
}

struct Run {
    report: Value,
    letter: Value,
    models: Vec<String>,
    leaked_secret: bool,
}

fn run(planner_fails: bool, gpt_fails: bool, letter_conflict: bool) -> Run {
    let source = compile_workflow(SOURCE).unwrap();
    let (mut journal, mut letter, mut models, mut leaked_secret) = (Journal::new(), Value::Null, vec![], false);
    for _ in 0..120 {
        let calls = match run_step(&source, &journal, &json!({})) {
            StepResult::Completed(value) => return Run { report: value, letter, models, leaked_secret },
            StepResult::Suspended(calls) => calls,
            other => panic!("{other:?}"),
        };
        for call in calls {
            let args = &call.args["args"];
            let value = match (call.kind.as_str(), call.args["tool"].as_str()) {
                ("now", _) => json!(AT),
                ("herder", Some("workflow_list")) => json!({"workflows": [
                    {"name": "daily-check", "builtin": false, "revision": 13, "triggers": [{"cron": "0 6 * * *"}]},
                    {"name": "example.api", "builtin": true, "revision": 1, "triggers": null},
                ]}),
                ("herder", Some("workflow_runs")) => {
                    match args["state"].as_str() {
                        Some("failed") => json!({"runs": [{
                            "id": "run-7", "state": "failed", "updated_at_ms": AT - 3_600_000,
                            "metadata": {"workflow_name": "hand-out"},
                            "error": "boom https://example.invalid/token-secret",
                        }]}),
                        Some("running") => json!({"runs": []}),
                        _ => json!({"runs": [{
                            "id": "run-8", "state": "completed", "updated_at_ms": AT - 7_200_000,
                            "result": {"date": "2027-01-01", "faults": {"stale": "1 unchanged"}, "notes": []},
                        }]}),
                    }
                }
                ("herder", Some("goal_list")) => json!({"tasks": [{
                    "id": "open-one", "from": "a", "state": "open", "standing": "free",
                    "at": "2027-01-01T05:00:00.000Z", "note": "do it",
                }]}),
                ("herder", Some("claude_daily_analysis_normalize")) => serde_json::to_value(
                    crate::workflows::claude_daily_analysis::normalize_tasks(args)
                ).unwrap(),
                ("herder", Some("mailbox_post")) => {
                    if letter_conflict {
                        journal.insert(call.key.clone(), JournalValue::Err {
                            ok: false,
                            error: "herder mailbox_post was refused: idempotency_conflict".into(),
                            rev: 0,
                            issued_rev: 0,
                        });
                        continue;
                    }
                    letter = args.clone();
                    json!({"post": {"seq": 1}})
                }
                ("agent.ask", _) => {
                    let who = format!("{}/{}", call.args["instance"].as_str().unwrap_or(""), call.args["model"].as_str().unwrap_or(""));
                    models.push(who);
                    let prompt = call.args["prompt"].as_str().unwrap();
                    if prompt.contains("planning the daily herder analysis") {
                        if planner_fails {
                            fail(&mut journal, &call.key, "planner down");
                            continue;
                        }
                        if prompt.contains("token-secret") { leaked_secret = true; }
                        let raw = r#"{"tasks":[
                            {"id":"failed-run","task":"Does the failed hand-out run matter?","check":"Cite run-7 and say whether it is broken."},
                            {"id":"open-item","task":"Is open-one moving?","check":"Cite the open item from the snapshot."}
                        ]}"#;
                        add(&mut journal, &call.key, crate::workflows::parse_structured(raw, &call.args["schema"]).unwrap());
                    } else if prompt.contains("GPT worker for the daily herder analysis") {
                        if gpt_fails {
                            fail(&mut journal, &call.key, "gpt down");
                            continue;
                        }
                        let raw = if prompt.contains("failed-run") {
                            r#"{"result":"hand-out run-7 failed an hour ago (error boom); it is broken.","faults":["hand-out failed run-7"]}"#
                        } else {
                            r#"{"result":"open-one is open since 05:00 UTC with no newer change.","faults":[]}"#
                        };
                        add(&mut journal, &call.key, crate::workflows::parse_structured(raw, &call.args["schema"]).unwrap());
                    } else if prompt.contains("checking GPT's daily herder analysis") {
                        let raw = r#"{"summary":"One broken workflow run and one stale open item.","verdicts":[
                            {"id":"failed-run","verdict":"broken","note":"run-7 error boom supports it"},
                            {"id":"open-item","verdict":"inconclusive","note":"only the open row is shown"}
                        ],"faults":["stale item open-one"]}"#;
                        add(&mut journal, &call.key, crate::workflows::parse_structured(raw, &call.args["schema"]).unwrap());
                    } else {
                        panic!("unexpected ask prompt: {prompt}");
                    }
                    continue;
                }
                other => panic!("{other:?}: {}", call.args),
            };
            add(&mut journal, &call.key, value);
        }
    }
    panic!("the daily analysis never ended");
}

#[test]
fn the_daily_trigger_names_the_role_routes_and_runs_once_a_day() {
    assert_eq!(at_ms(), AT);
    let triggers = workflow_triggers_from_source(SOURCE).unwrap();
    assert_eq!(triggers[0].cron.as_deref(), Some("0 6 * * *"));
}

#[test]
fn claude_hands_tasks_to_gpt_and_checks_the_results_in_one_report() {
    let Run { report, letter, models, leaked_secret } = run(false, false, false);
    assert_eq!(report["date"], json!("2027-01-01"));
    assert_eq!(report["complete"], json!(true));
    assert_eq!(report["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(report["tasks"][0]["id"], json!("failed-run"));
    assert_eq!(report["results"].as_array().unwrap().len(), 2);
    assert_eq!(report["results"][0]["result"], json!("hand-out run-7 failed an hour ago (error boom); it is broken."));
    assert_eq!(report["assessment"]["ok"], json!(true));
    assert_eq!(report["assessment"]["verdicts"][1]["verdict"], json!("inconclusive"));
    assert_eq!(report["faults"], json!(["hand-out failed run-7", "stale item open-one"]));
    assert_eq!(models, vec![
        "claude-code-local/sonnet",
        "opencode-noticeplace-local/opencodex/gpt-6-luna",
        "opencode-noticeplace-local/opencodex/gpt-6-luna",
        "claude-code-local/sonnet",
    ]);
    assert_eq!(letter["nonce"], json!("claude-daily-analysis:2027-01-01"));
    assert_eq!(letter["tag"], json!("report"));
    let text = letter["text"].as_str().unwrap();
    assert!(text.contains("failed-run") && text.contains("stale item open-one") && text.contains("complete: true"), "{text}");
    assert!(!leaked_secret, "a URL in a failed run reached Claude's planning prompt");
    assert!(!text.contains("token-secret"), "{text}");
}

#[test]
fn claude_planning_failure_is_a_fault_not_a_success_and_still_reports_once() {
    let Run { report, letter, models, .. } = run(true, false, false);
    assert_eq!(report["complete"], json!(false));
    assert_eq!(report["tasks"], json!([]));
    assert_eq!(models, vec!["claude-code-local/sonnet"]);
    let faults = report["faults"].as_array().unwrap();
    assert!(faults.iter().any(|fault| fault.as_str().unwrap().contains("claude planning: planner down")), "{report}");
    assert_eq!(letter["nonce"], json!("claude-daily-analysis:2027-01-01"));
    assert!(letter["text"].as_str().unwrap().contains("planner down"), "{letter}");
}

#[test]
fn gpt_worker_failures_are_reported_and_never_counted_as_working() {
    let Run { report, .. } = run(false, true, false);
    assert_eq!(report["complete"], json!(false));
    assert_eq!(report["results"].as_array().unwrap().len(), 2);
    assert!(report["results"].as_array().unwrap().iter().all(|row| row["ok"] == json!(false)), "{report}");
    let faults = report["faults"].as_array().unwrap();
    assert!(faults.iter().any(|fault| fault.as_str().unwrap().contains("gpt failed-run: gpt down")), "{report}");
    assert!(report["errors"].as_array().unwrap().iter().any(|fault| fault.as_str().unwrap().contains("gpt open-item: gpt down")), "{report}");
}

#[test]
fn a_report_letter_already_posted_for_the_day_is_not_a_fault() {
    let Run { report, .. } = run(false, false, true);
    assert_eq!(report["complete"], json!(true));
    assert_eq!(report["letter"], json!("already posted for this date"));
    assert!(report["errors"].as_array().unwrap().is_empty(), "{report}");
}
