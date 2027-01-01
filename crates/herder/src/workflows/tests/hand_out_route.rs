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

/// The engine tells the workflow what each place answered.
#[test]
fn a_failed_item_names_every_place_that_was_tried() {
    let source = compile_workflow("async function main() { try { await ask('x', { route: [{instance:'i',model:'a'},{instance:'i',model:'b'}] }); } catch (e) { return (e as any).tried; } }").unwrap();
    let mut journal = Journal::new();
    for _ in 0..4 {
        match run_step(&source, &journal, &json!({})) {
            StepResult::Completed(value) => return assert_eq!(json!(value), json!(["i/a: refused a", "i/b: refused b"])),
            StepResult::Suspended(calls) => for call in calls {
                let error = format!("workflow_ask:{}", json!({"action": "fallback", "error": format!("refused {}", call.args["model"].as_str().unwrap()), "unsent": true}));
                journal.insert(call.key, JournalValue::Err { ok: false, error, issued_rev: 0, rev: 0 });
            },
            other => panic!("{other:?}"),
        }
    }
    panic!("the ask does not end");
}

#[test]
fn hand_out_reports_the_last_dispatch_error_even_with_only_one_place() {
    let source = compile_workflow(include_str!("../../../workflows/hand-out.ts")).unwrap();
    let places = [
        ("fast-agent-local", "opencodex/pro100/gpt-6-luna", "workflow dispatch attempt limit reached: code: no room"),
        ("other", "model", "code: account_not_allowed"),
    ];
    for count in [1, 2] {
        let route = places[..count].iter().map(|(instance, model, _)| json!({"instance": instance, "model": model})).collect::<Vec<_>>();
        let start = json!({"id": "unban-receipts-ci", "topic": "antiwhorebot", "me": "herder-hands-job",
            "folder": "/srv/TelegramAuto/AntiWhoreBot", "prompt": "run CI", "route": route});
        let (mut journal, mut report) = (Journal::new(), Value::Null);
        for _ in 0..40 {
            let calls = match run_step(&source, &journal, &json!({})) {
                StepResult::Completed(_) => break,
                StepResult::Suspended(calls) => calls,
                other => panic!("{other:?}"),
            };
            for call in calls {
                let entry = if call.kind == "agent.ask" {
                    let (_, _, last_error) = places.iter().find(|(_, model, _)| call.args["model"].as_str() == Some(*model)).unwrap();
                    let (action, error) = if call.args["attempt"] == 1 {
                        ("retry", "earlier transient error")
                    } else {
                        ("fallback", *last_error)
                    };
                    let error = format!("workflow_ask:{}", json!({"action": action, "error": error, "unsent": true}));
                    JournalValue::Err { ok: false, error, issued_rev: 0, rev: 0 }
                } else {
                    let value = match call.args["tool"].as_str() {
                        Some("goal_list") => json!({"start": [start], "held": []}),
                        Some("goal_set") if call.args["args"]["answer"].is_object() => {
                            report = call.args["args"]["answer"].clone();
                            json!({})
                        }
                        _ => json!({}),
                    };
                    JournalValue::Ok { ok: true, value, issued_rev: 0, rev: 0 }
                };
                journal.insert(call.key, entry);
            }
        }
        assert_eq!(report["outcome"], "lost", "{report}");
        let result = report["result"].as_str().unwrap();
        let expected = places[..count].iter().map(|(instance, model, error)| format!("- {instance}/{model}: {error}")).collect::<Vec<_>>().join("\n");
        assert_eq!(result.split_once("\nPlaces tried:\n").map(|(_, details)| details), Some(expected.as_str()), "{result}");
        assert!(!result.contains("earlier transient error"), "{result}");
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
            let answer = &sets.last().unwrap()["answer"];
            assert_eq!(answer["until"], 4_102_444_800_000u64, "{sets:?}");
            assert_eq!((&answer["outcome"], &answer["result"]), (&json!("quota"), &json!("opus")));
        } else {
            assert!(sets.iter().all(|args| args["answer"].is_null()));
            assert!(asks >= 2);
        }
    }
}

/// The fixture of two Dot runs, both recorded by the export. The review reads every fresh export
/// once; a fault that repeats is listed with its sources, a fault seen once is only counted.
#[test]
fn a_fixture_of_exports_lists_a_repeated_fault_with_its_sources() {
    let source = compile_workflow(include_str!("../../../workflows/hand-out.ts")).unwrap();
    let dot = json!({"members": ["dot"]});
    let start = |id: &str| json!({"id": id, "topic": "plan", "me": "herder-hands-job", "folder": "/", "prompt": "do it", "route": [dot.clone()]});
    let (mut journal, mut reviews, mut stores, mut listed) = (Journal::new(), 0usize, Vec::new(), None);
    for _ in 0..60 {
        let calls = match run_step(&source, &journal, &json!({})) {
            StepResult::Completed(_) => break,
            StepResult::Suspended(calls) => calls,
            other => panic!("{other:?}"),
        };
        for call in calls {
            let args = &call.args["args"];
            let answer = match (call.kind.as_str(), call.args["tool"].as_str()) {
                ("agent.ask", _) if call.args["schema"]["properties"]["exports"].is_object() => {
                    reviews += 1;
                    assert!(call.args["prompt"].as_str().unwrap().contains("dot-actions-plan-one-dot-1"));
                    assert!(call.args["prompt"].as_str().unwrap().contains("dot-actions-plan-two-dot-1"));
                    Ok(json!({"exports": [
                        {"id": "dot-actions-plan-one-dot-1", "faults": ["result left empty", "result left empty"]},
                        {"id": "dot-actions-plan-one-dot-1", "faults": ["result left empty"]},
                        {"id": "dot-actions-plan-two-dot-1", "faults": ["result left empty", "pr named late"]},
                    ]}))
                }
                (_, Some("goal_list")) if args["watch"].is_object() =>
                    Ok(json!({"watch": {"step": "done", "note": "Dot completed the item", "pr": null}})),
                (_, Some("goal_list")) if args["hand"].is_object() && args["hand"]["rooms"].is_object() =>
                    Ok(json!({"hand": {"pick": {"id": "dot", "topic": "plan", "session": "dot-session-1"}, "seen": [], "letter": "go"}})),
                (_, Some("goal_list")) if args["hand"].is_object() => Ok(json!({"hand": {"seen": []}})),
                (_, Some("goal_list")) => Ok(json!({"start": [start("one"), start("two")], "held": []})),
                ("state.set", _) => { stores.push(call.args.clone()); Ok(json!({"revision": 2})) }
                ("artifact", _) if call.args["id"] == "dot-review-faults" => { listed = Some(call.args.clone()); Ok(Value::Null) }
                ("state.list", _) => Ok(json!([])),
                ("now", _) => Ok(json!(1000)),
                _ => Ok(json!({})),
            };
            journal.insert(call.key, match answer {
                Ok(value) => JournalValue::Ok { ok: true, value, issued_rev: 0, rev: 0 },
                Err(error) => JournalValue::Err { ok: false, error, issued_rev: 0, rev: 0 },
            });
        }
    }
    assert_eq!(reviews, 1, "the review reads the fixture once, both exports in one ask");
    let set = stores.last().expect("the counts are stored");
    assert_eq!(set["key"], "dot-review");
    let empty = set["value"]["faults"].as_array().unwrap().iter()
        .find(|one| one["fault"] == "result left empty").expect("the repeated fault is counted");
    assert_eq!(empty["seen"], 2);
    assert_eq!(empty["sources"], json!(["dot-actions-plan-one-dot-1", "dot-actions-plan-two-dot-1"]));
    let listed = listed.expect("the run attaches the short list");
    let text = listed["content"].as_str().unwrap();
    assert!(text.contains("result left empty"), "{text}");
    assert!(text.contains("dot-actions-plan-one-dot-1") && text.contains("dot-actions-plan-two-dot-1"), "{text}");
    assert!(!text.contains("pr named late"), "a fault seen once is not listed: {text}");
}

/// A run without fresh Dot exports reads nothing again: no review ask, no counts, no list.
#[test]
fn a_run_without_new_exports_reads_nothing_again() {
    let source = compile_workflow(include_str!("../../../workflows/hand-out.ts")).unwrap();
    let start = json!({"id": "one", "topic": "plan", "me": "herder-hands-job", "folder": "/", "prompt": "do it",
        "route": [json!({"instance": "i", "model": "luna"})]});
    let (mut journal, mut reviews, mut stores, mut listed, mut completed) = (Journal::new(), 0usize, 0usize, 0usize, None);
    'run: for _ in 0..40 {
        let calls = match run_step(&source, &journal, &json!({})) {
            StepResult::Completed(value) => { completed = Some(value); break 'run; }
            StepResult::Suspended(calls) => calls,
            other => panic!("{other:?}"),
        };
        for call in calls {
            let args = &call.args["args"];
            let answer = match (call.kind.as_str(), call.args["tool"].as_str()) {
                ("agent.ask", _) if call.args["schema"]["properties"]["exports"].is_object() => {
                    reviews += 1;
                    Ok(json!({"exports": []}))
                }
                ("agent.ask", _) => Ok(json!({"outcome": "done", "result": "ok"})),
                (_, Some("goal_list")) => Ok(json!({"start": [start], "held": []})),
                ("state.set", _) => { stores += 1; Ok(json!({"revision": 2})) }
                ("artifact", _) if call.args["id"] == "dot-review-faults" => { listed += 1; Ok(Value::Null) }
                _ => Ok(json!({})),
            };
            journal.insert(call.key, match answer {
                Ok(value) => JournalValue::Ok { ok: true, value, issued_rev: 0, rev: 0 },
                Err(error) => JournalValue::Err { ok: false, error, issued_rev: 0, rev: 0 },
            });
        }
    }
    let completed = completed.expect("the ordinary run still finishes");
    assert_eq!(completed[0]["outcome"], "done", "{completed}");
    assert_eq!((reviews, stores, listed), (0, 0, 0), "nothing is read again without fresh exports");
}

/// The answer the hand-out gives herder for the one item when every model it asks ends with `error`.
/// `class` is what the engine wrote about the failure; empty: a journal from before it did.
fn the_answer(route: &Value, class: &str, error: &str) -> Value {
    let source = compile_workflow(include_str!("../../../workflows/hand-out.ts")).unwrap();
    let start = json!({"id": "one", "topic": "plan", "me": "herder-hands-job", "folder": "/", "prompt": "do it", "route": route});
    let (mut journal, mut told) = (Journal::new(), Value::Null);
    for _ in 0..40 {
        let calls = match run_step(&source, &journal, &json!({})) {
            StepResult::Completed(_) => break,
            StepResult::Suspended(calls) => calls,
            other => panic!("{other:?}"),
        };
        for call in calls {
            let answer = match (call.kind.as_str(), call.args["tool"].as_str()) {
                ("agent.ask", _) => {
                    let action = if call.args["has_fallback"] == true { "fallback" } else { "fail" };
                    let mut failure = json!({"action": action, "error": error, "unsent": false, "busy": false});
                    if !class.is_empty() { failure["class"] = json!(class); }
                    Err(format!("workflow_ask:{failure}"))
                }
                (_, Some("goal_list")) => Ok(json!({"start": [start], "held": []})),
                (_, Some("goal_set")) => {
                    if call.args["args"]["answer"].is_object() { told = call.args["args"]["answer"].clone(); }
                    Ok(json!({}))
                }
                _ => Ok(json!({})),
            };
            journal.insert(call.key, match answer {
                Ok(value) => JournalValue::Ok { ok: true, value, issued_rev: 0, rev: 0 },
                Err(error) => JournalValue::Err { ok: false, error, issued_rev: 0, rev: 0 },
            });
        }
    }
    assert!(told.is_object(), "the hand-out does not end: {told}");
    told
}

/// Server-100, 30.12 18:44–18:55: the last place of a route refused the sign-in (401). The item went
/// back to its author as blocked with a bare provider error. It returns to the list open for an hour,
/// and herder is told which place refused, as its instance and model.
#[test]
fn a_refused_sign_in_at_the_last_place_gives_the_item_back_to_the_list_and_names_the_place() {
    use crate::application::coordination::channel::{GoalState, fold};
    use crate::application::coordination::hand_out;
    let place = |model: &str| json!({"instance": "oc", "model": model});
    let refused = r#"OpenCode turn reported an error: {"cause":"auth","class":null,"httpStatus":401,"message":"invalid api key"}"#;
    let channel = fold("{\"type\":\"task\",\"id\":\"one\",\"from\":\"lead\",\"text\":\"do one\",\"size\":\"S\"}\n");
    for (route, class, expected) in [
        (json!([place("p/m")]), "sign_in", Some("oc/p/m")),
        (json!([place("p/m"), place("p/n")]), "sign_in", Some("oc/p/n")),
        (json!([place("p/m")]), "transient", None),
        (json!([place("p/m")]), "", None),
    ] {
        let told = the_answer(&route, class, refused);
        let answer: hand_out::Answer = serde_json::from_value(told.clone()).unwrap();
        let got = hand_out::change(&channel.tasks["one"], &answer, 1_798_938_382_000);
        let ended = (told["outcome"].as_str(), got.state, got.assignee.as_deref());
        if let Some(place) = expected {
            assert_eq!(ended, (Some("sign_in_refused"), GoalState::Open, Some("")), "{route}");
            for text in [told["result"].as_str().unwrap(), got.note.as_str()] {
                assert!(text.contains(place) && text.contains("invalid api key"), "{text}");
            }
            assert_eq!(got.due.as_deref(), Some("2027-01-03T02:06:22.000Z"), "as long as the place is passed over");
        } else {
            // Not a refusal: the error says nothing about the item, so a fresh worker gets it before its author does.
            assert_eq!(ended, (Some("lost"), GoalState::Open, Some("")), "{route} {class}");
        }
    }
}

/// The sandbox has no `Date`: 30.12 every run that put an item off died with "not a function".
#[test]
fn an_item_put_off_gets_its_time_in_the_real_sandbox() {
    let source = compile_workflow(include_str!("../../../workflows/hand-out.ts")).unwrap();
    let start = json!({"id": "one", "topic": "plan", "me": "herder-hands-job", "folder": "/", "prompt": "do it",
        "route": [{"instance": "i", "model": "luna"}]});
    for (answer, due) in [
        (json!({"outcome": "waits", "result": "checks", "checked": "nothing"}), "2027-01-01T05:59:59Z"),
        (json!({"outcome": "done", "result": "draft", "checked": "nothing", "pr": "https://github.com/o/r/pull/1"}), "2027-01-01T20:59:59Z"),
    ] {
        let (mut journal, mut put_off) = (Journal::new(), None);
        for _ in 0..12 {
            let calls = match run_step(&source, &journal, &json!({})) {
                StepResult::Completed(_) => break,
                StepResult::Suspended(calls) => calls,
                other => panic!("{other:?}"),
            };
            for call in calls {
                let args = &call.args["args"];
                let value = match (call.kind.as_str(), call.args["tool"].as_str()) {
                    ("agent.ask", _) => answer.clone(),
                    // 2026-12-31T23:59:59Z
                    ("now", _) => json!(1_798_761_599_000u64),
                    (_, Some("goal_list")) => json!({"start": [start], "held": []}),
                    (_, Some("goal_set")) => {
                        if args["due"].is_string() { put_off = args["due"].as_str().map(str::to_owned); }
                        json!({})
                    }
                    _ => json!({}),
                };
                journal.insert(call.key, JournalValue::Ok { ok: true, value, issued_rev: 0, rev: 0 });
            }
            if put_off.is_some() { break; }
        }
        assert_eq!(put_off.as_deref(), Some(due), "{answer}");
    }
}

#[tokio::test]
async fn the_recorded_opencode_switch_keeps_the_answer_and_offers_the_next_place() {
    struct OpenCodeReplay(OpenCodeAnswerModel);
    impl WorkflowCompletionReader for OpenCodeReplay {
        fn completion(&self, native: &str, _: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
            Ok(Some(WorkflowCompletion { message_id: format!("{native}-answer"), text: native.into() }))
        }

        fn observe(&self, native: &str, _: Option<&str>, last: Option<&str>) -> AskObservation {
            AskObservation {
                opencode_answer_model: (native == "native-0").then(|| OpenCodeAnswerModel {
                    model: self.0.model.clone(), completed_ms: self.0.completed_ms,
                }),
                terminal_turn: true,
                outcome: self.completion(native, last),
                ..AskObservation::default()
            }
        }
    }

    let fixture: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/opencode-runner/model-switched.json"
    )).unwrap();
    let native = &fixture["data"][2];
    let actual = format!("{}/{}", native["model"]["providerID"].as_str().unwrap(), native["model"]["id"].as_str().unwrap());
    let requested = "opencode/deepseek-v4.1-flash-free";
    let child = Arc::new(RetryingChild::default());
    let directory = tempfile::tempdir().unwrap();
    let application = retry_host(directory.path(), &child, Arc::new(OpenCodeReplay(OpenCodeAnswerModel {
        model: actual.clone(), completed_ms: native["time"]["completed"].as_u64().unwrap(),
    })));
    let route = format!("[{{model:'{requested}',retries:2}},{{model:'next-place'}}]");
    let source = format!("async function main() {{
        const first = await ask('first item', {{route:{route}}});
        const next = await ask('next item', {{route:{route}}});
        return [first,next];
    }}");
    let run = application.start_run("opencode-switch".into(), source, Value::Null).unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.result, Some(json!(["native-0","native-1"])), "{:?}", done.error);
    assert_eq!(run_view::run_view(&done)["model_answers"], json!([
        {"ask":"0:agent.ask","requested_model":requested,"actual_model":actual}
    ]));
    let events = child.0.lock().unwrap();
    let created: Vec<_> = events.iter().filter(|event| event["op"] == "create")
        .map(|event| event["model"].as_str().unwrap()).collect();
    assert_eq!(created, [requested, "next-place"]);
    assert_eq!(events.iter().filter(|event| event["op"] == "deliver").count(), 2);
}
