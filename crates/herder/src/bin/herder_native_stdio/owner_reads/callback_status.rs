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
