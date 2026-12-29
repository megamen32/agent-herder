use super::*;

/// The models asked for one item when each of them is out of quota, in order.
fn asked(route: &Value) -> Vec<String> {
    let source = compile_workflow(include_str!("../../../workflows/hand-out.ts")).unwrap();
    let start = json!({"id": "one", "topic": "plan", "me": "herder-hands-job", "folder": "/", "prompt": "do it", "route": route});
    let (mut journal, mut models) = (Journal::new(), vec![]);
    for _ in 0..40 {
        let calls = match run_step(&source, &journal, &json!({})) {
            StepResult::Completed(_) => return models,
            StepResult::Suspended(calls) => calls,
            other => panic!("{other:?}"),
        };
        for call in calls {
            let answer = match (call.kind.as_str(), call.args["tool"].as_str()) {
                ("agent.ask", _) => {
                    models.push(call.args["model"].as_str().unwrap().to_owned());
                    // The engine waits for the reset when there is no next place: here that ends the item.
                    let action = if call.args["has_fallback"] == true { "fallback" } else { "fail" };
                    Err(format!("workflow_ask:{}", json!({"action": action, "error": "quota exhausted", "unsent": false, "busy": false})))
                }
                (_, Some("goal_list")) if call.args["args"]["hand"].is_object() => Ok(json!({"hand": {"seen": [], "pick": null}})),
                (_, Some("goal_list")) => Ok(json!({"start": [start], "held": []})),
                _ => Ok(json!({})),
            };
            journal.insert(call.key, match answer {
                Ok(value) => JournalValue::Ok { ok: true, value, issued_rev: 0, rev: 0 },
                Err(error) => JournalValue::Err { ok: false, error, issued_rev: 0, rev: 0 },
            });
        }
    }
    panic!("the hand-out does not end");
}

/// Server-100, 29.12 20:27: an item for Opus, then a Dot, then GPT waited for the reset of Claude's limit.
#[test]
fn a_model_out_of_quota_is_followed_by_the_models_after_a_dot() {
    let (model, dot) = (|name: &str| json!({"instance": "i", "model": name}), json!({"members": ["dot"]}));
    for (route, expected) in [
        (json!([model("opus"), dot, model("luna"), model("astra")]), vec!["opus", "luna", "astra"]),
        (json!([dot, model("luna"), dot, model("astra")]), vec!["luna", "astra"]),
        (json!([model("opus"), dot]), vec!["opus"]),
        (json!([dot]), vec![]),
    ] {
        assert_eq!(asked(&route), expected, "{route}");
    }
}

/// What the free judge writes goes through the engine's own reader of structured answers,
/// so an answer the engine cannot take shows here as a worker on the usual route.
#[test]
fn the_free_judge_answer_is_read_by_the_engine_and_moves_the_item() {
    let source = compile_workflow(include_str!("../../../workflows/hand-out.ts")).unwrap();
    let (gpt, glm) = (json!({"instance": "i", "model": "gpt"}), json!({"instance": "i", "model": "glm"}));
    let start = json!({"id": "one", "topic": "plan", "me": "herder-hands-job", "folder": "/", "prompt": "do it", "route": [gpt, glm],
        "router": {"models": [{"instance": "i", "model": "judge"}], "prompt": "which kind?", "by": "Free"}});
    for (written, expected) in [
        (r#"{"kind": "security", "reason": "handles sign in"}"#, "glm"),
        ("no idea", "gpt"),
    ] {
        let (mut journal, mut worker, mut told) = (Journal::new(), None, None);
        for _ in 0..40 {
            let calls = match run_step(&source, &journal, &json!({})) {
                StepResult::Completed(_) => break,
                StepResult::Suspended(calls) => calls,
                other => panic!("{other:?}"),
            };
            for call in calls {
                let args = &call.args["args"];
                let answer = match (call.kind.as_str(), call.args["tool"].as_str()) {
                    ("agent.ask", _) if call.args["model"] == "judge" => crate::workflows::parse_structured(written, &call.args["schema"])
                        .map_err(|errors| format!("workflow_ask:{}", json!({"action": "fail", "error": errors.join("; "), "unsent": false, "busy": false}))),
                    ("agent.ask", _) => {
                        worker.get_or_insert(call.args["model"].as_str().unwrap().to_owned());
                        Ok(json!({"outcome": "done", "result": "ok"}))
                    }
                    (_, Some("goal_list")) => Ok(json!({"start": [start], "held": []})),
                    (_, Some("goal_set")) if args["kindAnswer"].is_string() => {
                        told = args["kindAnswer"].as_str().map(str::to_owned);
                        Ok(json!({"task": {"kind": "security", "route": [glm]}}))
                    }
                    _ => Ok(json!({})),
                };
                journal.insert(call.key, match answer {
                    Ok(value) => JournalValue::Ok { ok: true, value, issued_rev: 0, rev: 0 },
                    Err(error) => JournalValue::Err { ok: false, error, issued_rev: 0, rev: 0 },
                });
            }
        }
        assert_eq!(worker.as_deref(), Some(expected), "{written}");
        assert_eq!(told.as_deref(), (expected == "glm").then_some("security: handles sign in"), "{written}");
    }
}

#[test]
fn the_last_quota_model_holds_a_long_reset_but_waits_for_a_short_one() {
    for (action, expected_due) in [("fallback", true), ("retry", false)] {
        let source = compile_workflow(include_str!("../../../workflows/hand-out.ts")).unwrap();
        let start = json!({
            "id": "one",
            "topic": "plan",
            "me": "herder-hands-job",
            "folder": "/",
            "prompt": "do it",
            "route": [{"instance": "i", "model": "opus"}]
        });
        let (mut journal, mut sets) = (Journal::new(), vec![]);
        let mut asks = 0;
        for _ in 0..8 {
            let calls = match run_step(&source, &journal, &json!({})) {
                StepResult::Completed(_) => break,
                StepResult::Suspended(calls) => calls,
                other => panic!("{other:?}"),
            };
            for call in calls {
                let answer = match (call.kind.as_str(), call.args["tool"].as_str()) {
                    ("agent.ask", _) => {
                        asks += 1;
                        Err(format!(
                            "workflow_ask:{}",
                            json!({
                                "action": action,
                                "error": "quota exhausted",
                                "unsent": false,
                                "busy": false,
                                "resetsAt": 4102444800000u64
                            })
                        ))
                    }
                    (_, Some("goal_list")) => Ok(json!({"start": [start], "held": []})),
                    (_, Some("goal_set")) => {
                        sets.push(call.args["args"].clone());
                        Ok(json!({}))
                    }
                    _ => Ok(json!({})),
                };
                journal.insert(call.key, match answer {
                    Ok(value) => JournalValue::Ok { ok: true, value, issued_rev: 0, rev: 0 },
                    Err(error) => JournalValue::Err { ok: false, error, issued_rev: 0, rev: 0 },
                });
            }
            if !expected_due && asks >= 2 {
                break;
            }
        }

        if expected_due {
            let due = "2100-01-01T00:00:00.000Z";
            assert!(sets.iter().any(|args| {
                args["state"] == "open"
                    && args["assignee"] == ""
                    && args["due"] == due
                    && args["note"].as_str().is_some_and(|note| note.contains("opus"))
            }), "{sets:?}");
        } else {
            assert!(sets.iter().all(|args| args["state"] != "open"));
            assert!(asks >= 2);
        }
    }
}
