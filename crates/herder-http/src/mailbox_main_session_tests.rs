use super::*;

fn owner_row(id: &str, reference: &str, kind: &str, parent: Value) -> Value {
    json!({
        "id": id, "session_ref": reference, "status": "idle", "lastActivity": 1000,
        "startedBy":{"by":"owner","reason":"project_thread"}, "human_stop":{"held":false},
        "archived":false, "parent":parent,
        "address":{"instance":{"node":"node","instance_id":"instance"},"native_session_id":id},
        "source":"registered_and_native", "workspace_source":"session_declaration",
        "workspace":{"node_ref":"node","path":"/work/shop","project_ref":"shop","purpose":null},
        "native":{"meta":{"kind":kind,"claudeWeb":true}}
    })
}

fn page(rows: Vec<Value>) -> Value {
    json!({"scope":"authorized_registered_sessions","complete":true,"native_coverage_complete":true,
        "next_cursor":null,"sessions":rows})
}

#[test]
fn incomplete_or_cross_instance_page_cannot_supply_a_new_holder() {
    let mut list = page(vec![owner_row(
        "chan_a",
        "opaque-parent",
        "project",
        Value::Null,
    )]);
    list["complete"] = json!(false);
    assert!(page_rows(&list, "node", "instance", false, |_| None).is_empty());
    list["complete"] = json!(true);
    assert!(page_rows(&list, "node", "different", false, |_| None).is_empty());
}

#[test]
fn only_known_project_room_receives_thread_candidate() {
    let mut parent = owner_row("chan_a", "opaque-parent", "project", Value::Null);
    parent["startedBy"] = json!({"by":"unknown","reason":"unknown"});
    let thread = owner_row("thread-a", "opaque-thread", "thread", json!("chan_a"));
    let list = page(vec![parent.clone(), thread.clone()]);
    let rows = page_rows(&list, "node", "instance", false, |_| None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session, "opaque-parent");
    assert_eq!(rows[0].home.as_deref(), Some("shop"));
    assert!(page_rows(&page(vec![thread]), "node", "instance", false, |_| None).is_empty());
    parent["workspace"] = Value::Null;
    let thread = owner_row("thread-a", "opaque-thread", "thread", json!("chan_a"));
    assert!(page_rows(
        &page(vec![parent, thread]),
        "node",
        "instance",
        false,
        |_| None
    )
    .is_empty());
}

#[test]
fn default_disabled_and_project_exclusion() {
    let settings = main_session::Settings::from_document(&json!({}));
    assert!(!settings.enabled("shop"));
    let settings = main_session::Settings::from_document(
        &json!({"mail":{"main_session":{"on":true,"off":["shop"]}}}),
    );
    assert!(!settings.enabled("shop"));
    assert!(settings.enabled("other"));
    assert!(!main_session::Settings::from_document(
        &json!({"mail":{"main_session":{"on":"true"}}})
    )
    .enabled("other"));
}

#[test]
fn notice_intent_is_only_for_assignment_never_a_turn() {
    let none = notice(
        "shop",
        &main_session::Decision::Renew {
            member: "member".into(),
        },
    );
    assert!(none.is_none());
    let yes = notice(
        "shop",
        &main_session::Decision::Assign {
            member: "member".into(),
            session: "opaque-parent".into(),
            explicit: false,
            reason: "fixture",
        },
    )
    .unwrap();
    assert_eq!(yes.session, "opaque-parent");
    assert_eq!(yes.member, "member");
    assert!(!yes.starts_turn);
}

#[test]
fn unknown_archive_stop_and_child_provenance_never_supply_candidate() {
    let source = owner_row("chan_a", "opaque-parent", "project", Value::Null);
    for (field, value) in [
        ("archived", Value::Null),
        ("human_stop", Value::Null),
        ("parentSession", json!({"native_session_id":"another"})),
        ("startedBy", json!({"by":"unknown","reason":"unknown"})),
        (
            "workspace",
            json!({"node_ref":"node","path":"/tmp/shop","project_ref":"shop"}),
        ),
    ] {
        let mut row = source.clone();
        row[field] = value;
        assert!(
            page_rows(&page(vec![row]), "node", "instance", false, |_| None).is_empty(),
            "{field}"
        );
    }
}
