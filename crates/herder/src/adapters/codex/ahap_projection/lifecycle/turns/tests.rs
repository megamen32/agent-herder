use super::*;
use crate::adapters::ahap_dispatch::{Action, Phase};

#[test]
fn exact_turn_or_idle_only() {
    let t = json!({"id":"a","status":{"type":"active"},"turns":[{"id":"t","status":"inProgress"}]});
    let idle = json!({"id":"a","status":"idle"});
    let o = json!({"inputId":"i","message":"hello","steer":true});
    assert_eq!(active(&t).unwrap(), "t");
    assert_eq!(plan(&t, &o, true).unwrap().1["expectedTurnId"], "t");
    assert!(plan(&t, &json!({"expectedTurnId":"wrong"}), false).is_err());
    assert!(plan(&idle, &o, true).is_err());
    assert_eq!(plan(&idle, &o, false).unwrap().0, "turn/start");
    let ack = json!({"turnId":"t"});
    assert_eq!(receipt(&ack, &json!("other"), "i"), uncertain());
    assert_eq!(receipt(&ack, &Value::Null, "i"), uncertain());
    assert_eq!(admission(&receipt(&ack, &json!("t"), "i"))["state"], "admitted");
    assert_eq!(admission(&control(Err(BAD)))["state"], "unknown");
    assert_eq!(admission(&control(Err(REFUSED)))["state"], "failed");
    let row = json!({"turnId":"t","item":{"type":"userMessage","clientId":"i"}});
    let page = json!({"data":[row],"nextCursor":null});
    assert_eq!(reconcile_page(&page, "i").unwrap()["turnId"], "t");
    assert!(reconcile_page(&page, "x").is_none());
    assert!(reconcile_page(&json!({"data":[row,row],"nextCursor":null}), "i").is_none());
}

#[test]
fn restart_never_replays_even_after_lost_reply() {
    let dir = tempfile::tempdir().unwrap();
    let profile = Profile::new("codex", METHODS).unwrap();
    let invoke = |method: &str, params: Value, script: Vec<(&str, Value)>| {
        let mut owner = Owner::default();
        let line = json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        let Action::Invoke(call) = profile.dispatch(Phase::Ready, line.to_string().as_bytes()).1.unwrap() else {
            panic!()
        };
        let mut steps = script.into_iter();
        let mut send = |name: &str, args: Value| {
            match name {
                "turn/start" => assert_eq!(args["clientUserMessageId"], "i"),
                "turn/steer" => assert_eq!(args["expectedTurnId"], "t"),
                "turn/interrupt" => assert_eq!(args, json!({"threadId":"a","turnId":"t"})),
                _ => {}
            }
            let (expected, value) = steps.next().expect("unexpected RPC");
            assert_eq!(name, expected);
            ((!value.is_null()).then_some(value).ok_or(BAD), vec![])
        };
        let out = call.finish(run(Edge { owner: &mut owner, send: &mut send }, dir.path(), &call)).unwrap();
        assert!(steps.next().is_none());
        out
    };
    let idle = json!({"thread":{"id":"a","status":"idle","modelProvider":"saved"}});
    let busy = json!({"thread":{"id":"a","status":"active","turns":[{"id":"t","status":"inProgress"}]}});
    let p = json!({"id":"a","options":{"message":"hello","queue":true,"inputId":"i"}});
    let ack = invoke(
        "sendMessage",
        p.clone(),
        vec![("thread/read", idle.clone()), ("thread/resume", idle), ("turn/start", json!({"turn":{"id":"t"}}))],
    );
    assert_eq!(ack["turnId"], "t");
    assert_eq!(invoke("sendMessage", p, vec![]), ack);
    assert_eq!(invoke("getMessageAdmission", json!({"id":"a","inputId":"i"}), vec![])["state"], "admitted");
    let p = json!({"id":"a","options":{"message":"hello","inputId":"j"}});
    assert_eq!(
        invoke("sendActiveMessage", p.clone(), vec![("thread/read", busy.clone()), ("turn/steer", Value::Null)]),
        uncertain()
    );
    assert_eq!(invoke("sendActiveMessage", p, vec![]), uncertain());
    let page = json!({"data":[{"turnId":"t","item":{"type":"userMessage","clientId":"j"}}],"nextCursor":null});
    let query = json!({"id":"a","inputId":"j"});
    assert_eq!(invoke("getCoordinationMessageAdmission", query.clone(), vec![])["state"], "unknown");
    assert_eq!(invoke("getMessageAdmission", query, vec![("thread/items/list", page)])["state"], "admitted");
    for mut script in [vec![("turn/interrupt", Value::Null)], vec![]] {
        script.insert(0, ("thread/read", busy.clone()));
        assert_eq!(invoke("stopTurn", json!({"id":"a"}), script), uncertain());
    }
}

#[test]
fn persisted_intent_survives_unwind_and_corruption_blocks_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let lost = std::panic::catch_unwind(|| {
        once(
            home,
            "a",
            "k",
            Some(|| {
                assert_eq!(once(home, "a", "k", None::<fn() -> Value>).unwrap(), uncertain());
                panic!("lost ack")
            }),
        )
    });
    assert!(lost.is_err());
    assert_eq!(once(home, "a", "k", Some(|| panic!("replay"))).unwrap(), uncertain());
    fs::write(home.join(LEGACY), "bad").unwrap();
    assert!(once(home, "a", "other", Some(|| panic!("invalid journal"))).is_err());
}
