use super::*;

fn proposal() -> Value {
    json!({"id":"pack","skills":["a","b"],"do":"project","project":"/work/shop","chats":3,
           "lastUsedMs":42,"reason":"used in one project"})
}

fn prepare_step(now: i64, stored: Value) -> Value {
    workflow_step(json!({"step":"prepare","now":now,"stored":stored,
        "destination":{"target":"fixture","instance_ref":"one"},"proposals":[proposal()]}))
    .unwrap()
}

fn receipt(name: &str) -> Value {
    json!({"name":name,"kind":"skill","instance_ref":"one","project":"/work/shop","scope":"project",
           "status":"project","outcome":"working","changed":false})
}

#[test]
fn only_complete_confirmed_receipts_mark_a_pack_seen() {
    let first = prepare_step(100, json!({}));
    let stored = &first["stored"];
    let id = &stored["pending"]["id"];
    let task =
        json!({"id":id,"answered":{"answer":APPLY,"text":first["question"]["question"]["text"]}});
    let resumed = workflow_step(json!({"step":"resume","stored":stored,"task":task})).unwrap();
    assert_eq!(
        resumed["mutations"][0]["args"],
        json!({
            "instance_ref":"one","kind":"skill","names":["a","b"],"project":"/work/shop","change":"project_only"
        })
    );
    let mut refused = receipt("b");
    refused["code"] = json!("not_present");
    let mut unconfirmed = receipt("b");
    unconfirmed["outcome"] = json!("not_confirmed");
    for (rows, succeeds) in [
        (vec![receipt("a")], false),
        (vec![receipt("a"), receipt("a")], false),
        (vec![receipt("a"), refused], false),
        (vec![receipt("a"), unconfirmed], false),
        (vec![receipt("a"), receipt("b")], true),
    ] {
        let finished = workflow_step(json!({"step":"finish","now":100+7*DAY_MS,
            "stored":stored,"task":task,"receipts":[{"instance_ref":"one","results":rows}]}))
        .unwrap();
        assert_eq!(finished["stored"]["seen"]["pack"].is_string(), succeeds);
        assert_eq!(finished["failed"].as_array().unwrap().is_empty(), succeeds);
        let mut next = finished["stored"].clone();
        assert_eq!(
            workflow_step(json!({"step":"resume","stored":next,"task":task})).unwrap()["action"],
            "close"
        );
        assert_eq!(
            workflow_step(json!({"step":"resume","stored":next,"task":{"id":id,"state":"done"}}))
                .unwrap()["action"],
            "clear"
        );
        next["pending"] = Value::Null;
        assert_eq!(
            prepare_step(100 + 14 * DAY_MS, next)["question"].is_null(),
            succeeds
        );
    }
}

#[test]
fn wait_or_defer_without_sending_a_mutation() {
    let first = prepare_step(100, json!({}));
    let stored = &first["stored"];
    let id = &stored["pending"]["id"];
    let resume =
        |task: Value| workflow_step(json!({"step":"resume","stored":stored,"task":task})).unwrap();
    assert_eq!(resume(Value::Null)["question"], first["question"]);
    assert_eq!(resume(json!({"id":id,"answer":APPLY}))["action"], "wait");
    let changed = json!({"id":id,"answered":{"answer":APPLY,"text":"a changed question"}});
    assert_eq!(resume(changed.clone())["action"], "wait");
    assert!(workflow_step(json!({"step":"finish","now":100,"stored":stored,
        "task":changed,"receipts":[]})).is_err());
    assert_eq!(
        resume(
            json!({"id":"different","answered":{"answer":APPLY,"text":first["question"]["question"]["text"]}})
        )["action"],
        "wait"
    );
    for answer in [MYSELF, LATER] {
        let task = json!({"id":id,"answered":{"answer":answer,"text":first["question"]["question"]["text"]}});
        assert_eq!(resume(task.clone())["action"], "keep");
        let done = workflow_step(json!({"step":"finish","now":100,"stored":stored,
            "task":task,"receipts":[]}))
        .unwrap();
        let mut next = done["stored"].clone();
        next["pending"] = Value::Null;
        assert!(prepare_step(100 + 7 * DAY_MS, next.clone())["question"].is_null());
        assert!(prepare_step(100 + 30 * DAY_MS, next)["question"].is_object());
    }
}

#[test]
fn scan_normalizes_registered_inventory_and_projects() {
    let request = scan_input(&json!({
        "now":100,"instance_ref":"one","kept":{},
        "listing":{"instance_ref":"one","harness":"codex","support":{"skill":{"supported":true}},
                   "extensions":[{"name":"old","status":"disabled"}]},
        "projects":{"projects":[{"project_ref":"/work/shop","native":null}]}
    }).to_string()).unwrap();
    assert_eq!(request.skills[0].harness, "codex");
    assert_eq!(request.skills[0].enabled, Some(false));
    assert_eq!(request.projects[0].name, "shop");
    assert_eq!(request.projects[0].folder, "/work/shop");
}
