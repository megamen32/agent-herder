use super::*;

fn row(id: &str, role: &str) -> Value {
    json!({"id": id, "role": role, "text": id})
}

fn receipt(id: &str) -> Value {
    json!({"outcome": "confirmed", "native_receipt_id": format!("ahap-receipt:v1:{{\"kind\":\"message\",\"native_id\":\"{id}\"}}")})
}

// The recipe runs in the engine of server-100, not in node: a good night, call by call.
#[test]
fn a_good_night_walks_the_whole_path_in_the_engine() {
    let source = compile_workflow(include_str!("../../../workflows/nightly-live-path.ts")).unwrap();
    let (mut journal, mut rows, mut ended, mut tools) = (Journal::new(), vec![], vec![], vec![]);
    for _ in 0..60 {
        let calls = match run_step(&source, &journal, &json!({"night": "n1", "account": "fixture-account"})) {
            StepResult::Completed(value) => {
                assert_eq!(value["check"], json!({"kind": "ok"}));
                assert_eq!(tools, ["session_create", "deliver_message", "session_archive"]);
                return;
            }
            StepResult::Suspended(calls) => calls,
            other => panic!("{other:?}"),
        };
        for call in calls {
            let value = match call.kind.as_str() {
                "now" => json!(1),
                "sleep" => Value::Null,
                "mcp" => {
                    let tool = call.args["tool"].as_str().unwrap().to_owned();
                    let mut turn = |prompt: &str, answer: &str| {
                        rows.extend([row(prompt, "user"), row(answer, "assistant")]);
                        ended.push(answer.to_owned());
                        receipt(prompt)
                    };
                    let value = match tool.as_str() {
                        "session_create" => json!({"create": {"session_ref": "session:1"}, "prompt": turn("p1", "a1")}),
                        "deliver_message" => turn("p2", "a2"),
                        "session_messages" => json!({"page": {"messages": rows, "ended_message_ids": ended}}),
                        "session_archive" => json!({"archived": true}),
                        other => panic!("{other}"),
                    };
                    if tool != "session_messages" { tools.push(tool); }
                    value
                }
                other => panic!("{other}: {}", call.args),
            };
            add(&mut journal, &call.key, value);
        }
    }
    panic!("the night never ended");
}

#[test]
fn a_script_that_cannot_start_says_why() {
    let outcome = run_step("exports.x = 1; async function main() {}", &Journal::new(), &Value::Null);
    let StepResult::Failed(error) = outcome else { panic!("{outcome:?}") };
    assert!(error.contains("exports is not defined"), "{error}");
}
