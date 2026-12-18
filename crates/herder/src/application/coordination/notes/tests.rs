use super::*;
const A: Actor<'_> = Actor {
    principal: "owner-a",
    session: Some("a"),
    local_host: "host",
};
const B: Actor<'_> = Actor {
    principal: "owner-b",
    session: Some("b"),
    local_host: "host",
};

#[test]
fn nested_workspace_global_expiry_and_ownership() {
    let path = super::super::fixture_path();
    let store = Store::new(&path);
    let create = json!({"kind":"info","cwd":"/A","paths":["B/file"],"message":"first","authorSessionId":"a","ttlSeconds":60,"requestKey":"note-a"});
    let note = store
        .note_at("coordination_note_create", create.clone(), &A, 1)
        .unwrap();
    assert_eq!(
        store
            .note_at("coordination_note_create", create, &A, 2)
            .unwrap(),
        note
    );
    store.note_at("coordination_note_create",json!({"kind":"info","cwd":"/A/B","message":"second","authorSessionId":"b","ttlSeconds":60}),&B,1).unwrap();
    store.note_at("coordination_note_create",json!({"kind":"info","cwd":"/AB","message":"unrelated","authorSessionId":"b","ttlSeconds":60}),&B,1).unwrap();
    let q = store.note_at("coordination_note_create",json!({"kind":"question","scope":"global","message":"owner?","authorSessionId":"a","ttlSeconds":60}),&A,1).unwrap();
    let listed = store
        .note_at(
            "coordination_note_list",
            json!({"cwd":"/A/B","path":"file"}),
            &B,
            2,
        )
        .unwrap();
    assert_eq!(listed["notes"].as_array().unwrap().len(), 2);
    assert_eq!(
        store
            .note_at("coordination_note_list", json!({"cwd":"/A"}), &A, 2)
            .unwrap()["notes"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        store
            .note_at(
                "coordination_note_list",
                json!({"cwd":"/A/B","hostId":"peer"}),
                &B,
                2
            )
            .unwrap()["notes"],
        json!([])
    );
    assert_eq!(
        store
            .note_at("coordination_note_list", json!({"scope":"global"}), &B, 2)
            .unwrap()["notes"],
        json!([q["note"]])
    );
    assert_eq!(
        store
            .note_at(
                "coordination_note_update",
                json!({"noteId":note["note"]["id"],"authorSessionId":"b","message":"x"}),
                &B,
                3
            )
            .unwrap_err()
            .0,
        "not_note_author"
    );
    let impersonation = Actor { session: None, ..B };
    assert_eq!(
        store
            .note_at(
                "coordination_note_delete",
                json!({"noteId":note["note"]["id"],"authorSessionId":"a"}),
                &impersonation,
                3
            )
            .unwrap_err()
            .0,
        "not_note_author"
    );
    let claim = json!({"questionId":q["note"]["id"],"readerSessionId":"b"});
    let claimed = store
        .note_at("coordination_ownership_claim", claim.clone(), &B, 3)
        .unwrap();
    assert_eq!(
        store
            .note_at("coordination_ownership_claim", claim, &B, 4)
            .unwrap(),
        claimed
    );
    let close = json!({"questionId":q["note"]["id"],"answererSessionId":"b","answer":"resolved"});
    let closed = store
        .note_at("coordination_ownership_answer", close.clone(), &B, 5)
        .unwrap();
    let reopened = Store::new(&path);
    assert_eq!(
        reopened
            .note_at("coordination_ownership_answer", close, &B, 6)
            .unwrap(),
        closed
    );
    assert_eq!(
        reopened
            .note_at("coordination_note_list", json!({"scope":"global"}), &A, 7)
            .unwrap()["notes"],
        json!([])
    );
    assert_eq!(
        reopened
            .note_at(
                "coordination_note_get",
                json!({"noteId":note["note"]["id"]}),
                &A,
                60_001
            )
            .unwrap()["note"],
        Value::Null
    );
    std::fs::remove_file(path).unwrap();
}

#[test]
fn optional_notes_do_not_block_delivery() {
    let path = super::super::fixture_path();
    let store = Store::new(path.join("missing.sqlite"));
    let context = store.delivery_context("host", "/A", "a", false, "exact original");
    assert_eq!(context.message, "exact original");
    assert!(context.notes_unavailable);
}
