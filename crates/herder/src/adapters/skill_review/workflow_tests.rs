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
fn apply_names_confirmed_and_failed_skills_including_unchanged_switches() {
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
        let finished = workflow_step(json!({"step":"finish","now":100+DAY_MS,
            "stored":stored,"task":task,"receipts":[{"instance_ref":"one","results":rows}]}))
        .unwrap();
        assert!(finished["stored"]["seen"]["pack"].is_string());
        assert_eq!(finished["failed"].as_array().unwrap().is_empty(), succeeds);
        assert!(finished["note"].as_str().unwrap().contains("a"));
        assert!(finished["note"].as_str().unwrap().contains("b"));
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
        assert!(prepare_step(100 + 14 * DAY_MS, next)["question"].is_null());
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
    assert!(
        workflow_step(json!({"step":"finish","now":100,"stored":stored,
        "task":changed,"receipts":[]}))
        .is_err()
    );
    assert_eq!(
        resume(
            json!({"id":"different","answered":{"answer":APPLY,"text":first["question"]["question"]["text"]}})
        )["action"],
        "wait"
    );
    for (answer, action) in [(MYSELF, "keep"), (LATER, "later")] {
        let task = json!({"id":id,"answered":{"answer":answer,"text":first["question"]["question"]["text"]}});
        let resumed = resume(task.clone());
        assert_eq!(resumed["action"], action);
        assert!(resumed["mutations"].is_null());
        let done = workflow_step(json!({"step":"finish","now":100,"stored":stored,
            "task":task,"receipts":[]}))
        .unwrap();
        let mut next = done["stored"].clone();
        next["pending"] = Value::Null;
        assert!(prepare_step(100 + 7 * DAY_MS, next.clone())["question"].is_null());
        assert_eq!(
            prepare_step(100 + 30 * DAY_MS, next)["question"].is_object(),
            answer == LATER
        );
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

#[test]
fn moscow_date_and_expiration_are_stable_across_restarts() {
    let at = DateTime::parse_from_rfc3339("2027-01-02T21:00:00Z")
        .unwrap()
        .timestamp_millis();
    let first = prepare_step(at, json!({}));
    let stored = &first["stored"];
    assert_eq!(stored["pending"]["id"], "skill-review-2027-01-03");
    assert_eq!(stored["pending"]["deadline"], at + 7 * DAY_MS);
    assert_eq!(first["question"]["title"], "Лишние скиллы: 1 предложение");
    let expired =
        workflow_step(json!({"step":"expire","now":at+7*DAY_MS,"stored":stored})).unwrap();
    let mut next = expired["stored"].clone();
    assert_eq!(next["pending"]["note"], expired["note"]);
    next["pending"] = Value::Null;
    assert!(prepare_step(at + 7 * DAY_MS, next)["question"].is_null());
}

#[test]
fn a_top_level_error_is_not_a_success_even_with_matching_rows() {
    let first = prepare_step(100, json!({}));
    let stored: Stored = serde_json::from_value(first["stored"].clone()).unwrap();
    let pending = stored.pending.unwrap();
    let receipt = json!({"instance_ref":"one","error":"source_unavailable",
        "results":[receipt("a"),receipt("b")]});
    assert!(confirmed(&pending, &pending.proposals[0], &receipt).is_empty());
}
