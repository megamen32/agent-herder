//! A create whose runner died before the answer, and the model a create asks for, through the
//! real `herder_zcode_ahap` binary and the fake native server.
#[path = "support/zcode_fake.rs"]
mod zcode_fake;

use herder::application::adapter_lease::Store;
use serde_json::{Value, json};
use zcode_fake::*;

fn project() -> Fixture {
    let fixture = Fixture::new();
    register_projects(&fixture.server_root(), &[("proj", fixture.cwd.to_str().unwrap())]);
    fixture
}

fn create(id: u64, fixture: &Fixture, extra: Value) -> Value {
    let mut options = json!({"name": "probe", "cwd": fixture.cwd});
    options.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    json!({"jsonrpc": "2.0", "id": id, "method": "createSession", "params": {"options": options}})
}

/// The journal exactly as a runner killed inside its fenced write leaves it.
fn die_while_sending(fixture: &Fixture, input: &str) {
    let store = Store::new(&fixture.state, "local", "zcode-official").unwrap();
    let journal = store.load().unwrap();
    let killed = store.send(&journal, "trace", input, || Err(std::io::Error::other("killed")));
    assert!(killed.is_err());
    assert_eq!(fixture.journal().pending.as_deref(), Some(input));
}

#[test]
fn a_create_cut_by_a_killed_runner_does_not_block_the_next_runner() {
    let fixture = project();
    die_while_sending(&fixture, "create:lost");
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let (_, replies) = run_writer(&fixture, &[create(10, &fixture, json!({}))]);
    assert_eq!(replies[0]["result"]["id"], NEW_SESSION, "{}", replies[0]);
    assert_eq!(fake.creates(), 1, "the lost create is not repeated");
    let journal = fixture.journal();
    assert_eq!(journal.pending, None);
    assert_eq!(journal.receipts["create:lost"], "create-unknown");
}

#[test]
fn a_message_cut_by_a_killed_runner_still_waits_for_its_admission() {
    let fixture = project();
    die_while_sending(&fixture, "send:lost");
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let (_, replies) = run_writer(&fixture, &[create(10, &fixture, json!({}))]);
    assert_eq!(replies[0]["error"]["data"]["notSubmitted"], true, "{}", replies[0]);
    assert_eq!(fake.creates(), 0);
    assert_eq!(fixture.journal().pending.as_deref(), Some("send:lost"));
}

#[test]
fn a_create_uses_the_model_it_asks_for() {
    let fixture = project();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let ask = create(10, &fixture, json!({"model": "prov/glm$high"}));
    let (_, replies) = run_writer(&fixture, &[ask]);
    assert_eq!(replies[0]["result"]["id"], NEW_SESSION, "{}", replies[0]);
    let sent = &fake.created()[0];
    assert_eq!(
        sent["model"],
        json!({"providerId": "prov", "modelId": "glm", "options": {"reasoningLevel": "high"}})
    );
    assert_eq!(sent["thoughtLevel"], "high");
}

#[test]
fn an_unknown_model_is_refused_with_the_models_that_exist() {
    let fixture = project();
    let fake = Fake::spawn(&fixture.server_root(), Scenario::default());
    let ask = |id, model: &str| create(id, &fixture, json!({"model": model}));
    let (_, replies) = run_writer(&fixture, &[ask(10, "prov/other$high"), ask(11, "prov/glm")]);
    for reply in &replies {
        assert_eq!(reply["error"]["data"]["notSubmitted"], true, "{reply}");
        let reason = reply["error"]["data"]["reason"].as_str().unwrap();
        assert!(reason.contains("prov/glm$low|high"), "{reason}");
    }
    assert_eq!(fake.creates(), 0, "nothing falls back to another model silently");
}
