use serde_json::{Value, json};

pub(super) fn observe(policy: &super::OwnerPolicy, child: &str, observation: Value) -> Value {
    let receipts = super::read_store(policy).and_then(|db| {
        herder::application::completion::outbox_for_child(&db, child)
            .map_err(|_| "scope_unavailable")
    });
    project(observation, child, receipts)
}

fn project(mut observation: Value, child: &str, receipts: super::ReadResult<Vec<Value>>) -> Value {
    observation["session_ref"] = json!(child);
    observation["callbacks"] = Value::Array(receipts.unwrap_or_else(|code| {
        observation["callback_warning"] = json!(code);
        Vec::new()
    }));
    observation
}

#[test]
fn handoff_delivery_authoritative_projection() {
    let observed = json!({"status":"idle","session_ref":"wrong","callbacks":[{"state":"acked"}]});
    let receipts = vec![json!({"child":"c","parent":"p","state":"acked"})];
    assert_eq!(
        project(observed.clone(), "c", Ok(receipts.clone())),
        json!({"status":"idle","session_ref":"c","callbacks":receipts})
    );
    let unavailable = project(observed, "c", Err("scope_unavailable"));
    assert_eq!(unavailable["callbacks"], json!([]));
    assert_eq!(unavailable["callback_warning"], "scope_unavailable");
}

#[test]
fn handoff_delivery_pending_then_ack_or_timeout() {
    use crate::workflows::{Journal, JournalValue, StepResult, run_step};
    let recipe: Value =
        serde_json::from_str(include_str!("../../../../workflows/limit-handoff.json")).unwrap();
    let source = crate::workflows::compile_workflow(recipe["source"].as_str().unwrap()).unwrap();
    let args = json!({"create":{"request_key":"key"},"parent_ref":"p","reset_at_ms":42});
    for timeout in [false, true] {
        let mut journal = Journal::new();
        let mut creates = Vec::new();
        let mut clock = 40;
        let mut done = false;
        for _ in 0..32 {
            let step = run_step(&source, &journal, &args);
            let StepResult::Suspended(calls) = step else {
                assert_eq!(
                    step,
                    StepResult::Completed(json!(if timeout { "escalated" } else { "delivered" }))
                );
                done = true;
                break;
            };
            let call = &calls[0];
            let value = match call.kind.as_str() {
                "state.get" => json!({"target":"owner","instance_ref":"i"}),
                "decide" => herder::workflows::native_decision(&call.args).unwrap(),
                "now" => json!(clock),
                "state.set" => Value::Null,
                "sleep" => {
                    clock = if timeout { 900042 } else { 100 };
                    Value::Null
                }
                "mcp" => match call.args["tool"].as_str().unwrap() {
                    "session_create" => {
                        creates.push(call.args.clone());
                        if creates.len() == 1 || timeout {
                            json!({"effect":"pending","state":"queued","task_ref":"t"})
                        } else {
                            json!({"create":{"effect":"confirmed","session_ref":"c"}})
                        }
                    }
                    "session_status" if !timeout => {
                        json!({"session_ref":"c","callbacks":[{"child":"c","parent":"p","state":"acked"}]})
                    }
                    "human_request_create" if timeout => json!({"request":{"request_id":"h"}}),
                    _ => panic!("{call:?}"),
                },
                _ => panic!("{call:?}"),
            };
            journal.insert(
                call.key.clone(),
                JournalValue::Ok {
                    ok: true,
                    value,
                    rev: 0,
                    issued_rev: 0,
                },
            );
        }
        assert!(done);
        assert_eq!(creates.len(), 2);
        assert_eq!(creates[0], creates[1]);
    }
}
