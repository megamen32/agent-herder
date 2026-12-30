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
fn a_dot_run_exports_context_and_links_the_result() {
    let source = include_str!("../../../workflows/hand-out.ts");
    assert!(source.contains("dotActionExport"), "the Dot result must name its action export");
    assert!(source.contains("artifact("), "the Dot action export must be readable as a workflow artifact");
    assert!(source.contains("Input for Dot improvement analysis"), "the artifact must be handed to improvement analysis");
}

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
