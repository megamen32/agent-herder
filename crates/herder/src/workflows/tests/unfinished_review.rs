//! Exercise the shipped review recipe through the actual workflow guest.
use super::*;

fn review(
    source: &str,
    saved: &mut BTreeMap<String, Value>,
    rows: &Value,
    statuses: &Value,
    asks: &mut usize,
) -> Value {
    let mut journal = Journal::new();
    for _ in 0..60 {
        let calls = match run_step(source, &journal, &json!({})) {
            StepResult::Completed(value) => return value,
            StepResult::Suspended(calls) => calls,
            other => panic!("{other:?}"),
        };
        for call in calls {
            let answer = match (call.kind.as_str(), call.args["tool"].as_str()) {
                ("now", _) => json!(10 * 60 * 60_000u64),
                ("herder", Some("session_list")) => json!({"sessions": rows}),
                ("herder", Some("session_status")) => {
                    let id = call.args["args"]["session_ref"].as_str().unwrap();
                    statuses[id].clone()
                }
                ("state.get", _) => {
                    let key = call.args["key"].as_str().unwrap();
                    saved.get(key).cloned().unwrap_or(Value::Null)
                }
                ("state.set", _) => {
                    let key = call.args["key"].as_str().unwrap();
                    saved.insert(key.to_owned(), call.args["value"].clone());
                    json!({"revision": 1})
                }
                ("agent.ask", _) => {
                    *asks += 1;
                    assert_eq!(call.args["model"], "opencodex/gpt-6-luna");
                    let prompt = call.args["prompt"].as_str().unwrap();
                    assert!(prompt.contains("session:a") && prompt.contains("session:b"));
                    json!({"sessions": [
                        {"ref": "session:a", "left": "проверить", "next": "тесты"},
                        {"ref": "session:b", "left": "выкатить", "next": "проверка"}
                    ]})
                }
                ("report", _) => Value::Null,
                _ => panic!("unexpected call: {call:?}"),
            };
            journal.insert(call.key, JournalValue::Ok {
                ok: true, value: answer, issued_rev: 0, rev: 0,
            });
        }
    }
    panic!("unfinished review did not complete")
}

#[test]
fn one_review_is_cleared_durably_when_all_sessions_finish() {
    let source = compile_workflow(include_str!("../../../workflows/unfinished-review.ts")).unwrap();
    let mut saved = BTreeMap::new();
    let mut asks = 0;
    let rows = json!([
        {"session_ref": "session:a", "title": "A", "lastActivity": 1},
        {"session_ref": "session:b", "title": "B", "lastActivity": 2}
    ]);
    let abandoned = json!({
        "session:a": {"status": "failed", "lastActivityAt": 1, "failure": {"code": "quota"}},
        "session:b": {"status": "failed", "lastActivityAt": 2, "failure": {"code": "lost"}}
    });
    let first = review(&source, &mut saved, &rows, &abandoned, &mut asks);
    assert_eq!(asks, 1);
    assert_eq!(first["left"].as_array().unwrap().len(), 2);

    let healthy = json!({
        "session:a": {"status": "completed", "lastActivityAt": 3, "assistant": "done"},
        "session:b": {"status": "completed", "lastActivityAt": 4, "assistant": "done"}
    });
    let second = review(&source, &mut saved, &rows, &healthy, &mut asks);
    assert_eq!(second["left"], json!([]));
    assert_eq!(saved.get("left"), Some(&json!([])));

    let third = review(&source, &mut saved, &json!([]), &json!({}), &mut asks);
    assert_eq!(third["left"], json!([]));
    assert_eq!(asks, 1, "no new model call for an empty scan");
}
