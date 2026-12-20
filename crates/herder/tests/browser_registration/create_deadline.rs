use super::*;
use std::time::Instant;

/// Live 20.12 17:26 MSK: the ChatGPT profile sat at its tab limit, the adapter
/// waited a full minute and then asked the owner. That refusal reached MCP at
/// 63 s; the client had cut the call at 60 s and never learned that nothing
/// was created.
#[test]
fn slow_create_answers_with_its_durable_task_before_the_client_deadline() {
    const CLIENT_DEADLINE: Duration = Duration::from_secs(45);
    // The fake `tab-limit` profile holds createSession for 50 s, then refuses.
    const ADAPTER_WAIT: Duration = Duration::from_secs(50);
    let fixture = Fixture::new();
    let profile = fixture.profile("chatgpt", "tab-limit");
    let mut wire = Wire::open(&profile);
    wire.timeout = ADAPTER_WAIT + Duration::from_secs(10);
    let create = json!({"instance_ref":"tab-limit","prompt":"first","request_key":"first"});

    let started = Instant::now();
    let first = wire.call("session_create", create.clone());
    let answered = started.elapsed();
    let task = task_id(&first).to_owned();
    assert!(
        answered < CLIENT_DEADLINE,
        "answered after {answered:?}: {first}"
    );

    // The same key attaches to that task; it never starts a second create.
    let again = wire.call("session_create", create.clone());
    assert_eq!(task_id(&again), task, "{again}");
    wire.task_capable = false;
    let pending = wire.call("session_create", create.clone());
    let pending = &pending["result"]["structuredContent"];
    assert_eq!(pending["create"]["effect"], "pending", "{pending}");
    assert_eq!(pending["task_ref"], task.as_str(), "{pending}");

    // Once the adapter answers, the refusal lands under the same task.
    wire.task_capable = true;
    let deadline = Instant::now() + ADAPTER_WAIT;
    let refusal = loop {
        let reply = wire.rpc("tasks/get", json!({"taskId": task.as_str()}));
        if reply["result"]["status"] == "completed" {
            break reply["result"]["result"]["structuredContent"].clone();
        }
        assert!(Instant::now() < deadline, "{reply}");
        std::thread::sleep(Duration::from_millis(500));
    };
    assert_eq!(refusal["code"], "chatgpt_tab_limit", "{refusal}");
    assert_eq!(refusal["create"]["effect"], "none", "{refusal}");
    assert!(refusal["human_request"].is_object(), "{refusal}");

    // From now on the same key answers with that refusal at once.
    wire.task_capable = false;
    let replay = wire.call("session_create", create);
    assert_eq!(
        replay["result"]["structuredContent"]["code"], "chatgpt_tab_limit",
        "{replay}"
    );
    assert_eq!(
        fixture.native_calls("createSession").len(),
        1,
        "one native create for every call under this key"
    );
    drop(wire);
}
