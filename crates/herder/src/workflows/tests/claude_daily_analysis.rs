use super::*;

const SOURCE: &str = include_str!("../../../workflows/claude-daily-analysis.ts");
const AT: i64 = 1_798_783_200_000; // 2027-01-01T06:00:00Z

fn at_ms() -> i64 {
    chrono::DateTime::parse_from_rfc3339("2027-01-01T06:00:00Z")
        .unwrap()
        .timestamp_millis()
}

fn fail(journal: &mut Journal, call_key: &str, message: &str) {
    journal.insert(
        call_key.into(),
        JournalValue::Err {
            ok: false,
            error: format!(
                "workflow_ask:{}",
                json!({"action": "fail", "error": message, "unsent": false, "busy": false})
            ),
            rev: 0,
            issued_rev: 0,
        },
    );
}

struct Run {
    report: Value,
    letter: Value,
    models: Vec<String>,
    prompts: Vec<String>,
    leaked_secret: bool,
}

fn run(planner_fails: bool, gpt_fails: bool, letter_conflict: bool) -> Run {
    run_with(
        planner_fails,
        gpt_fails,
        letter_conflict,
        None,
        None,
        false,
        false,
    )
}

fn run_with(
    planner_fails: bool,
    gpt_fails: bool,
    letter_conflict: bool,
    focus: Option<&str>,
    assessment_override: Option<&str>,
    assessment_fails: bool,
    long_output: bool,
) -> Run {
    let source = compile_workflow(SOURCE).unwrap();
    let (mut journal, mut letter, mut models, mut prompts, mut leaked_secret) =
        (Journal::new(), Value::Null, vec![], vec![], false);
    let args = json!({"focus": focus});
    for _ in 0..120 {
        let calls = match run_step(&source, &journal, &args) {
            StepResult::Completed(value) => {
                return Run {
                    report: value,
                    letter,
                    models,
                    prompts,
                    leaked_secret,
                }
            }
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
                ("herder", Some("workflow_runs")) => match args["state"].as_str() {
                    Some("failed") => {
                        assert_eq!(args["updated_since_ms"], json!(AT - 86_400_000));
                        assert_eq!(args["updated_until_ms"], json!(AT));
                        assert_eq!(args["limit"], json!(50));
                        json!({"runs": [{
                            "id": "run-7", "state": "failed", "updated_at_ms": AT - 3_600_000,
                            "metadata": {"workflow_name": "hand-out"},
                            "error": "boom https://example.invalid/token-secret",
                        }]})
                    }
                    Some("running") => {
                        assert_eq!(args["updated_until_ms"], json!(AT - 3_600_000));
                        assert_eq!(args["limit"], json!(50));
                        json!({"runs": []})
                    }
                    _ => json!({"runs": [{
                        "id": "run-8", "state": "completed", "updated_at_ms": AT - 7_200_000,
                        "result": {"date": "2027-01-01", "faults": {"stale": "1 unchanged"}, "notes": []},
                    }]}),
                },
                ("herder", Some("goal_list")) => json!({"tasks": [{
                    "id": "open-one", "from": "a", "state": "open", "standing": "free",
                    "at": "2027-01-01T05:00:00.000Z", "note": "do it",
                }]}),
                ("herder", Some("claude_daily_analysis_normalize")) => serde_json::to_value(
                    crate::workflows::claude_daily_analysis::normalize_tasks(args),
                )
                .unwrap(),
                ("herder", Some("mailbox_post")) => {
                    if letter_conflict {
                        journal.insert(
                            call.key.clone(),
                            JournalValue::Err {
                                ok: false,
                                error: "herder mailbox_post was refused: idempotency_conflict"
                                    .into(),
                                rev: 0,
                                issued_rev: 0,
                            },
                        );
                        continue;
                    }
                    letter = args.clone();
                    json!({"post": {"seq": 1}})
                }
                ("agent.ask", _) => {
                    let who = format!(
                        "{}/{}",
                        call.args["instance"].as_str().unwrap_or(""),
                        call.args["model"].as_str().unwrap_or("")
                    );
                    models.push(who);
                    let prompt = call.args["prompt"].as_str().unwrap();
                    prompts.push(prompt.to_owned());
                    if prompt.contains("planning the daily herder analysis") {
                        if planner_fails {
                            fail(&mut journal, &call.key, "planner down");
                            continue;
                        }
                        if prompt.contains("token-secret") {
                            leaked_secret = true;
                        }
                        let raw = if long_output {
                            let tasks = (1..=3)
                                .map(|index| {
                                    json!({
                                        "id": format!("long-{index}"),
                                        "task": "t".repeat(1200),
                                        "check": "c".repeat(600),
                                    })
                                })
                                .collect::<Vec<_>>();
                            json!({"tasks": tasks}).to_string()
                        } else {
                            r#"{"tasks":[
                                {"id":"failed-run","task":"Does the failed hand-out run matter?","check":"Cite run-7 and say whether it is broken."},
                                {"id":"open-item","task":"Is open-one moving?","check":"Cite the open item from the snapshot."}
                            ]}"#.to_owned()
                        };
                        add(
                            &mut journal,
                            &call.key,
                            crate::workflows::parse_structured(&raw, &call.args["schema"]).unwrap(),
                        );
                    } else if prompt.contains("GPT worker for the daily herder analysis") {
                        if gpt_fails {
                            fail(&mut journal, &call.key, "gpt down");
                            continue;
                        }
                        let raw = if long_output {
                            let faults = (0..10)
                                .map(|index| format!("worker fault {index}: {}", "f".repeat(380)))
                                .collect::<Vec<_>>();
                            json!({"result": "r".repeat(4000), "faults": faults}).to_string()
                        } else if prompt.contains("failed-run") {
                            r#"{"result":"hand-out run-7 failed an hour ago (error boom); it is broken.","faults":["hand-out failed run-7"]}"#.to_owned()
                        } else {
                            r#"{"result":"open-one is open since 05:00 UTC with no newer change.","faults":[]}"#.to_owned()
                        };
                        add(
                            &mut journal,
                            &call.key,
                            crate::workflows::parse_structured(&raw, &call.args["schema"]).unwrap(),
                        );
                    } else if prompt.contains("checking GPT's daily herder analysis") {
                        if assessment_fails {
                            fail(&mut journal, &call.key, "assessment down");
                            continue;
                        }
                        let raw = assessment_override.unwrap_or(r#"{"summary":"One broken workflow run and one stale open item.","verdicts":[
                            {"id":"failed-run","verdict":"broken","note":"run-7 error boom supports it"},
                            {"id":"open-item","verdict":"inconclusive","note":"only the open row is shown"}
                        ],"faults":["stale item open-one"]}"#);
                        add(
                            &mut journal,
                            &call.key,
                            crate::workflows::parse_structured(raw, &call.args["schema"]).unwrap(),
                        );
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
    let Run {
        report,
        letter,
        models,
        leaked_secret,
    } = run(false, false, false);
    assert_eq!(report["date"], json!("2027-01-01"));
    assert_eq!(report["complete"], json!(true));
    assert_eq!(report["tasks"].as_array().unwrap().len(), 2);
    assert_eq!(report["tasks"][0]["id"], json!("failed-run"));
    assert_eq!(report["results"].as_array().unwrap().len(), 2);
    assert_eq!(
        report["results"][0]["result"],
        json!("hand-out run-7 failed an hour ago (error boom); it is broken.")
    );
    assert_eq!(report["assessment"]["ok"], json!(true));
    assert_eq!(
        report["assessment"]["verdicts"][1]["verdict"],
        json!("inconclusive")
    );
    assert_eq!(
        report["faults"],
        json!(["hand-out failed run-7", "stale item open-one"])
    );
    assert_eq!(
        models,
        vec![
            "claude-code-local/sonnet",
            "opencode-noticeplace-local/opencodex/gpt-6-luna",
            "opencode-noticeplace-local/opencodex/gpt-6-luna",
            "claude-code-local/sonnet",
        ]
    );
    assert_eq!(letter["nonce"], json!("claude-daily-analysis:2027-01-01"));
    assert_eq!(letter["tag"], json!("report"));
    let text = letter["text"].as_str().unwrap();
    assert!(
        text.contains("failed-run")
            && text.contains("stale item open-one")
            && text.contains("complete: true"),
        "{text}"
    );
    assert!(
        !leaked_secret,
        "a URL in a failed run reached Claude's planning prompt"
    );
    assert!(!text.contains("token-secret"), "{text}");
}

#[test]
fn assessment_requires_exactly_one_verdict_for_every_task_id() {
    let missing = r#"{"summary":"partial","verdicts":[
        {"id":"failed-run","verdict":"broken","note":"supported"}
    ],"faults":[]}"#;
    let Run { report, letter, .. } =
        run_with(false, false, false, None, Some(missing), false, false);
    assert_eq!(report["assessment"]["ok"], json!(false), "{report}");
    assert_eq!(report["complete"], json!(false), "{report}");
    assert!(
        report["assessment"]["error"]
            .as_str()
            .unwrap()
            .contains("exactly one verdict"),
        "{report}"
    );
    assert!(
        letter["text"]
            .as_str()
            .unwrap()
            .contains("assessment error:"),
        "{letter}"
    );

    let repeated_and_foreign = r#"{"summary":"invalid ids","verdicts":[
        {"id":"failed-run","verdict":"broken","note":"supported"},
        {"id":"failed-run","verdict":"works","note":"duplicate"},
        {"id":"stranger","verdict":"inconclusive","note":"not a task"}
    ],"faults":[]}"#;
    let Run { report, .. } = run_with(
        false,
        false,
        false,
        None,
        Some(repeated_and_foreign),
        false,
        false,
    );
    assert_eq!(report["assessment"]["ok"], json!(false), "{report}");
    assert_eq!(report["complete"], json!(false), "{report}");
}

#[test]
fn safe_text_masks_mixed_case_urls_and_quoted_values_with_spaces() {
    let focus = r#"token='ordinary secret with spaces'; {"api_key": "json secret with spaces"}; password="escaped \"secret\" with spaces"; HTTPS://example.invalid/private; hTtP://example.invalid/also-private"#;
    let Run { prompts, .. } = run_with(false, false, false, Some(focus), None, false, false);
    let planning = &prompts[0];
    assert!(
        !planning.contains("ordinary secret with spaces"),
        "{planning}"
    );
    assert!(!planning.contains("json secret with spaces"), "{planning}");
    assert!(!planning.contains("escaped \\\"secret\\\" with spaces"), "{planning}");
    assert!(planning.contains("password=\"<cut>\""), "{planning}");
    assert!(
        !planning.contains("HTTPS://example.invalid/private"),
        "{planning}"
    );
    assert!(
        !planning.contains("hTtP://example.invalid/also-private"),
        "{planning}"
    );
    assert!(planning.contains("token='<cut>'"), "{planning}");
    assert!(planning.contains("\"api_key\": \"<cut>\""), "{planning}");
    assert!(planning.contains("<url>"), "{planning}");
}

#[test]
fn long_report_keeps_task_results_assessment_error_and_faults_under_the_limit() {
    let Run { report, letter, .. } = run_with(false, false, false, None, None, true, true);
    let text = letter["text"].as_str().unwrap();
    assert_eq!(report["complete"], json!(false), "{report}");
    assert!(text.len() <= 8000, "{} chars", text.len());
    for id in ["long-1", "long-2", "long-3"] {
        assert!(text.contains(id), "missing {id}: {text}");
    }
    assert!(text.contains("assessment error: assessment down"), "{text}");
    assert!(text.contains("faults: "), "{text}");
    assert!(
        text.contains("(+"),
        "the report should note omitted faults: {text}"
    );
}

#[test]
fn claude_planning_failure_is_a_fault_not_a_success_and_still_reports_once() {
    let Run {
        report,
        letter,
        models,
        ..
    } = run(true, false, false);
    assert_eq!(report["complete"], json!(false));
    assert_eq!(report["tasks"], json!([]));
    assert_eq!(models, vec!["claude-code-local/sonnet"]);
    let faults = report["faults"].as_array().unwrap();
    assert!(
        faults.iter().any(|fault| fault
            .as_str()
            .unwrap()
            .contains("claude planning: planner down")),
        "{report}"
    );
    assert_eq!(letter["nonce"], json!("claude-daily-analysis:2027-01-01"));
    assert!(
        letter["text"].as_str().unwrap().contains("planner down"),
        "{letter}"
    );
}

#[test]
fn gpt_worker_failures_are_reported_and_never_counted_as_working() {
    let Run { report, .. } = run(false, true, false);
    assert_eq!(report["complete"], json!(false));
    assert_eq!(report["results"].as_array().unwrap().len(), 2);
    assert!(
        report["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["ok"] == json!(false)),
        "{report}"
    );
    let faults = report["faults"].as_array().unwrap();
    assert!(
        faults
            .iter()
            .any(|fault| fault.as_str().unwrap().contains("gpt failed-run: gpt down")),
        "{report}"
    );
    assert!(
        report["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|fault| fault.as_str().unwrap().contains("gpt open-item: gpt down")),
        "{report}"
    );
}

#[test]
fn a_report_letter_already_posted_for_the_day_is_not_a_fault() {
    let Run { report, .. } = run(false, false, true);
    assert_eq!(report["complete"], json!(true));
    assert_eq!(report["letter"], json!("already posted for this date"));
    assert!(report["errors"].as_array().unwrap().is_empty(), "{report}");
}
