use super::*;
use crate::workflows::{compile_workflow, run_step, stamp_journal, Journal, StepResult};
use std::collections::BTreeMap;

fn row(session_ref: &str, left: &str) -> Row {
    Row {
        session_ref: session_ref.into(),
        title: session_ref.into(),
        left: left.into(),
        next: String::new(),
    }
}

#[test]
fn reconcile_keeps_unseen_and_stalled_rows_and_replaces_only_fresh_rows() {
    assert_eq!(
        reconcile(Scan {
            kept: vec![
                row("unreadable", "keep"),
                row("outside-window", "keep"),
                row("stalled", "keep"),
                row("healthy", "drop"),
                row("reviewed", "old"),
            ],
            seen: ["stalled", "healthy", "reviewed"].map(String::from).into(),
            stalled: ["stalled", "reviewed"].map(String::from).into(),
            fresh: vec![row("reviewed", "new")],
        }),
        vec![
            row("unreadable", "keep"),
            row("outside-window", "keep"),
            row("stalled", "keep"),
            row("reviewed", "new"),
        ]
    );
}

#[test]
fn legacy_unknown_and_malformed_decisions_do_not_produce_a_summary() {
    for (input, message) in [
        (json!({"name":"legacy"}), "unknown decision"),
        (
            json!({"name":"unfinished-review.reconcile","args":{}}),
            "invalid unfinished-review scan",
        ),
    ] {
        assert!(
            matches!(decision(&input), JournalValue::Err { error, .. } if error.starts_with(message))
        );
    }
}

const AT: u64 = 1_800_000_000_000;
const HOUR: u64 = 3_600_000;

#[derive(Default)]
struct Fixture {
    state: BTreeMap<String, Value>,
    prompts: Vec<Value>,
}

impl Fixture {
    fn scan(&mut self, source: &str, statuses: &[(&str, Value)], answers: Value) -> Value {
        let mut journal = Journal::new();
        for _ in 0..30 {
            let calls = match run_step(source, &journal, &json!({})) {
                StepResult::Completed(value) => return value,
                StepResult::Suspended(calls) => calls,
                other => panic!("{other:?}"),
            };
            for call in &calls {
                let key = || call.args["key"].as_str().unwrap();
                let value = match (call.kind.as_str(), call.args["tool"].as_str()) {
                    ("now", _) => json!(AT),
                    ("herder", Some("session_list")) => {
                        let sessions: Vec<_> = statuses.iter().map(|(id, status)| {
                            json!({"session_ref":id,"title":id,"lastActivity":status["lastActivityAt"]})
                        }).collect();
                        json!({"sessions":sessions})
                    }
                    ("herder", Some("session_status")) => {
                        let id = call.args["args"]["session_ref"].as_str().unwrap();
                        let value = &statuses
                            .iter()
                            .find(|(candidate, _)| *candidate == id)
                            .unwrap()
                            .1;
                        if value.is_null() {
                            stamp_journal(
                                &mut journal,
                                call,
                                JournalValue::Err {
                                    ok: false,
                                    error: "fixture unavailable".into(),
                                    rev: 0,
                                    issued_rev: 0,
                                },
                            );
                            continue;
                        }
                        value.clone()
                    }
                    ("agent.ask", _) => {
                        self.prompts.push(call.args.clone());
                        json!({"sessions":answers})
                    }
                    ("state.get", _) => self.state.get(key()).cloned().unwrap_or(Value::Null),
                    ("state.set", _) => {
                        self.state.insert(key().into(), call.args["value"].clone());
                        json!({"revision":1})
                    }
                    ("decide", _) => {
                        stamp_journal(&mut journal, call, decision(&call.args));
                        continue;
                    }
                    ("report", _) => Value::Null,
                    _ => panic!("unexpected call: {call:?}"),
                };
                stamp_journal(
                    &mut journal,
                    call,
                    JournalValue::Ok {
                        ok: true,
                        value,
                        rev: 0,
                        issued_rev: 0,
                    },
                );
            }
        }
        panic!("unfinished-review did not finish");
    }
}

#[test]
fn unfinished_review_saves_one_summary_and_clears_only_observed_healthy_rows() {
    let source = compile_workflow(include_str!("../../../workflows/unfinished-review.ts")).unwrap();
    let mut guest = Fixture::default();
    let healthy = json!({"status":"completed","assistant":"done"});
    let running = json!({"status":"running","lastActivityAt":AT-5*HOUR});
    let failed = json!({"status":"failed","lastActivityAt":AT-2*HOUR});
    let initial = [
        ("stuck", running),
        ("dead", failed),
        ("fresh", healthy.clone()),
    ];
    let no_answer = guest.scan(&source, &initial, json!([]));
    assert_eq!(no_answer["silent"], json!(["dead", "stuck"]));
    assert!(!guest.state.contains_key("read"));
    guest.prompts.clear();

    let result = guest.scan(
        &source,
        &initial,
        json!([
            {"ref":"stuck","left":"tests"},{"ref":"dead","left":"deployment"}
        ]),
    );
    assert_eq!(
        result["summary"],
        json!(["stuck — tests", "dead — deployment"])
    );
    assert_eq!(guest.prompts.len(), 1);
    let prompt = &guest.prompts[0];
    assert_eq!(prompt["model"], "opencodex/gpt-6-luna");
    assert_eq!(prompt["questions"], false);
    assert!(prompt["prompt"]
        .as_str()
        .unwrap()
        .contains("stuck | running_without_activity"));
    assert!(prompt["prompt"]
        .as_str()
        .unwrap()
        .contains("dead | ended_without_answer"));
    assert_eq!(
        guest.state["read"],
        json!({"stuck":AT-5*HOUR,"dead":AT-2*HOUR})
    );
    assert_eq!(
        guest.scan(&source, &initial, Value::Null)["left"],
        result["left"]
    );

    let moved = [
        (
            "stuck",
            json!({"status":"running","lastActivityAt":AT-HOUR}),
        ),
        ("dead", Value::Null),
    ];
    let kept = guest.scan(&source, &moved, json!([{"ref":"stuck","left":"release"}]));
    assert_eq!(
        kept["summary"],
        json!(["dead — deployment", "stuck — release"])
    );
    assert_eq!(kept["unreadable"][0]["session_ref"], "dead");
    assert_eq!(guest.prompts.len(), 2);

    let cleared = guest.scan(
        &source,
        &[("stuck", healthy.clone()), ("dead", healthy)],
        Value::Null,
    );
    assert_eq!(cleared["left"], json!([]));
    assert_eq!(guest.state["left"], json!([]));
    assert_eq!(guest.scan(&source, &[], Value::Null)["left"], json!([]));
    assert_eq!(guest.prompts.len(), 2);
}
