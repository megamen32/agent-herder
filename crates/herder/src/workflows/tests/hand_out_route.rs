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
