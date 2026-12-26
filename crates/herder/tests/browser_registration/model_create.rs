use super::*;

/// The answer of a finished create, its warnings included.
fn finished(wire: &mut Wire, args: Value) -> Value {
    let response = wire.call("session_create", args);
    let id = task_id(&response).to_owned();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let task = wire.rpc("tasks/get", json!({"taskId": id}));
        if task["result"]["status"] == "completed" {
            return task["result"]["result"].clone();
        }
        assert!(std::time::Instant::now() < deadline, "{task}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Found 26.12.2026 before a task above Instant was started: the page of ChatGPT selects its model on a send, by the label
/// of the picker, and herder dropped that label at a create. The first message then went out on the free default.
#[test]
fn the_first_message_of_a_new_chat_names_the_requested_picker_label() {
    let fixture = Fixture::new();
    let mut wire = Wire::open(&fixture.profile("chatgpt", "model-switch"));
    let result = finished(&mut wire, json!({"instance_ref":"model-switch","prompt":"first","request_key":"labelled","model":"6.2 Sol Medium"}));
    assert_ne!(result["isError"], true, "{result}");
    assert!(result["structuredContent"]["warnings"].is_null(), "{result}");
    let sent = fixture.native_calls("sendMessage");
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0]["model"], "6.2 Sol Medium");
    // The empty chat itself takes no model.
    assert_eq!(fixture.native_calls("createSession")[0]["model"], Value::Null);
    drop(wire);
}
