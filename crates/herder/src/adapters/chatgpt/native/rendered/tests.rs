use super::*;

#[test]
fn first_send_keeps_local_checks_and_receipt_when_reads_are_paused() {
    for (available, cooldown) in [(true, true), (false, false)] {
        for (op, expected) in [
            ("baseline", Action::LocalOnly),
            ("receipt", Action::Observe),
        ] {
            assert_eq!(
                action(&json!({"op":op,"id":null}), available, cooldown),
                expected
            );
        }
        for args in [
            json!({"op":"baseline","id":"old"}),
            json!({"op":"baseline","id":null,"recovery":{}}),
        ] {
            assert_eq!(action(&args, available, cooldown), Action::Reject);
        }
    }
}

#[test]
fn admission_table() {
    for (op, bez, flag) in [
        ("click", true, "cdpClick"),
        ("fill", false, "cdpInput"),
        ("click", false, ""),
        ("receipt", true, ""),
    ] {
        let mut args = json!({});
        prepare(&mut args, op, "a", bez);
        assert_eq!(args["op"], op);
        assert_eq!(args["scope"], "a");
        assert_eq!(args["cdpClick"] == true, flag == "cdpClick");
        assert_eq!(args["cdpInput"] == true, flag == "cdpInput");
    }
    use Action::*;
    for (op, available, cooldown, expected) in [
        ("read", true, false, Native),
        ("read", true, true, Observe),
        ("read", false, false, Reject),
        ("click", false, false, LocalOnly),
        ("click", true, true, LocalOnly),
        ("receipt", true, true, Pending),
        ("activity", true, true, Reject),
    ] {
        assert_eq!(
            action(&json!({"op":op,"id":"chat"}), available, cooldown),
            expected
        );
    }
    let (r, _) = fixture();
    assert_eq!(action(&r, true, false), Observe);
    assert_eq!(pending(&r), json!({"id":null,"messageId":null}));
    let envelope = json!({"origin":ORIGIN,"scope":"a"});
    assert!(validate(&envelope, "a").is_ok());
    assert!(validate(&envelope, "b").is_err());
}

fn fixture() -> (Value, Value) {
    let local = "local-chatgpt:ee3dcb56-e8f5-425a-9c1a-4a048e2e2996";
    (
        json!({"op":"receipt","scope":"a","ticket":"t","text":"hello","before":[],"id":null}),
        json!({"scope":"a","ticket":"t","target":null,"clicked":1,"route":"chat","known":false,
       "locals":[local],"local":local,"expected":0,"href":"https://chatgpt.com/c/chat",
       "user":"prompt","search":"prompt","text":"hello","answer":"reply","response":"reply",
       "body":"world","following":true,"busy":false}),
    )
}

#[test]
fn exact_first_receipt() {
    let (r, s) = fixture();
    assert_eq!(decide(&r, &s, false, 180_002), Outcome::Native);
    assert_eq!(decide(&r, &s, true, 180_002), Outcome::Return(pending(&r)));
    assert_eq!(decide(&r, &s, false, 0), Outcome::Reject);
    assert_eq!(
        turn(&r, &s),
        Some(json!({"id":"chat","messageId":"prompt"}))
    );
    for delta in [
        json!({"interrupted":true}),
        json!({"outsideSend":true}),
        json!({"expected":1}),
        json!({"known":true}),
        json!({"ticket":"other"}),
        json!({"scope":"other"}),
        json!({"locals":[]}),
        json!({"locals":[s["local"],"other"]}),
        json!({"local":"other"}),
        json!({"route":"old"}),
        json!({"href":"https://chatgpt.com/c/chat?x"}),
        json!({"text":"hello "}),
        json!({"user":null}),
        json!({"answer":"prompt","response":"prompt"}),
        json!({"search":"other"}),
        json!({"response":"other"}),
        json!({"following":false}),
        json!({"body":""}),
        json!({"target":"old"}),
    ] {
        let mut changed = s.clone();
        changed
            .as_object_mut()
            .unwrap()
            .extend(delta.as_object().unwrap().clone());
        assert_eq!(turn(&r, &changed), None, "{delta}");
    }
    for (k, v) in [
        ("before", json!(["old"])),
        ("observedId", json!("other")),
        ("id", json!("chat")),
    ] {
        let mut changed = r.clone();
        changed[k] = v;
        assert_eq!(turn(&changed, &s), None);
    }
}

#[test]
fn settling_expires_without_replay() {
    let (r, s) = fixture();
    assert!(settling(&r, &s, 4000));
    assert!(!settling(&r, &s, 4001));
    assert!(!settling(&r, &Value::Null, 2));
    for (k, v) in [
        ("ticket", json!("other")),
        ("interrupted", json!(true)),
        ("locals", json!([])),
    ] {
        let mut changed = s.clone();
        changed[k] = v;
        assert!(!settling(&r, &changed, 2));
    }
    for (k, v) in [("op", json!("read")), ("id", json!("chat"))] {
        let mut changed = r.clone();
        changed[k] = v;
        assert!(!settling(&changed, &s, 2));
    }
}

#[test]
fn no_replay_when_inventory_is_partial() {
    let (r, mut s) = fixture();
    assert_eq!(
        decide(&r, &s, true, 2),
        Outcome::Confirm(json!({"id":"chat","messageId":"prompt"}))
    );
    s["answer"] = Value::Null;
    assert_eq!(decide(&r, &s, false, 4000), Outcome::Return(pending(&r)));
    assert_eq!(decide(&r, &s, false, 4001), Outcome::Native);
    assert_eq!(decide(&r, &s, true, 4001), Outcome::Return(pending(&r)));
    s["locals"] = json!([s["local"], "other"]);
    assert_eq!(decide(&r, &s, false, 4001), Outcome::Reject);
}

#[test]
fn mounted_answer_without_prompt_passage_is_display_only() {
    let (_, mut s) = fixture();
    s.as_object_mut().unwrap().remove("text");
    s["degraded"] = json!(true);
    let r = json!({"op":"read","id":"chat","scope":"a","displayOnly":true,"gateDenied":true});
    let partial = turn(&r, &s).unwrap();
    assert_eq!(
        partial["messages"],
        json!([{"id":"reply","role":"assistant","text":"world","completionStatus":"finished_successfully","endTurn":true}])
    );
    assert_eq!(partial["omitted"], true);
    for delta in [
        json!({"route":"other"}),
        json!({"scope":"other"}),
        json!({"renderedId":"other"}),
        json!({"busy":true}),
        json!({"response":"other"}),
        json!({"outsideSend":true}),
    ] {
        let mut changed = s.clone();
        changed
            .as_object_mut()
            .unwrap()
            .extend(delta.as_object().unwrap().clone());
        assert!(turn(&r, &changed).is_none());
    }
    for key in ["displayOnly", "gateDenied"] {
        let mut strict = r.clone();
        strict[key] = json!(false);
        assert!(turn(&strict, &s).is_none());
    }
}

#[test]
fn cooldown_cursor_survives_native_history() {
    let (_, mut s) = fixture();
    let r = json!({"op":"read","scope":"a","id":"chat"});
    assert!(!probe(&r, false));
    assert!(probe(&r, true));
    assert_eq!(turn(&r, &s), None);
    s["renderedId"] = json!("prompt");
    let partial = turn(&r, &s).unwrap();
    assert_eq!(partial["omitted"], true);
    assert_eq!(
        partial["messages"],
        json!([{"id":"prompt","role":"user","text":"hello"},{"id":"reply","role":"assistant","text":"world"}])
    );
    use crate::adapters::chatgpt::passive::snapshot_complete;
    let messages: Vec<NormalizedMessage> =
        serde_json::from_value(partial["messages"].clone()).unwrap();
    let cursor = messages.last().unwrap().id.as_str();
    assert!(!snapshot_complete(
        Some(true),
        None,
        Some(cursor),
        &messages
    ));
    let full: Vec<NormalizedMessage> = serde_json::from_value(json!([
        {"id":"prompt","role":"user","text":"hello"},
        {"id":"reply","role":"assistant","text":"world"},
        {"id":"next","role":"user","text":"follow-up"}]))
    .unwrap();
    assert!(snapshot_complete(
        Some(false),
        Some("prompt"),
        Some(cursor),
        &full
    ));
    let index = full.iter().position(|m| m.id == cursor).unwrap();
    assert_eq!(full[index + 1].id, "next");
    s["busy"] = json!(true);
    assert_eq!(turn(&r, &s), None);
    s["busy"] = json!(false);
    s["renderedId"] = json!("other");
    assert_eq!(turn(&r, &s), None);
}
