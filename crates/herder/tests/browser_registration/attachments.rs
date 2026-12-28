use super::*;

#[test]
fn attachments_reach_first_prompt_action_and_envelope_with_exact_replay() {
    let fixture = Fixture::new();
    let profile = fixture.profile("chatgpt", "uploads");
    let mut wire = Wire::open(&profile);
    let create =
        json!({"instance_ref":"uploads","prompt":"","attachments":files(),"request_key":"first"});
    let parent = task_id(&wire.call("session_create", create.clone())).to_owned();
    let created = task_body(&mut wire, &parent);
    assert_eq!(created["prompt"]["outcome"], "confirmed", "{created}");
    let session = &created["create"]["session_ref"];
    let action = json!({"session_ref":session,"mode":"queue","request_key":"next","message":"caption","attachments":files()});
    let child = task_id(&wire.call("deliver_message", action.clone())).to_owned();
    assert_eq!(task_body(&mut wire, &child)["outcome"], "confirmed");
    let sender = json!({"hostId":"peer","harness":"codex","nativeSessionId":"caller"});
    let envelope = json!({"target":{"hostId":"browser-node","harness":"chatgpt","nativeSessionId":"created-native"},
        "sender":sender,"inputId":"envelope","message":"","attachments":files()});
    let envelope_task = task_id(&wire.call("deliver_envelope", envelope.clone())).to_owned();
    assert_eq!(task_body(&mut wire, &envelope_task)["outcome"], "confirmed");
    drop(wire);

    let mut wire = Wire::open(&profile);
    assert_eq!(
        task_id(&wire.call("session_create", create.clone())),
        parent
    );
    assert_eq!(
        task_id(&wire.call("deliver_message", action.clone())),
        child
    );
    assert_eq!(
        task_id(&wire.call("deliver_envelope", envelope)),
        envelope_task
    );
    let receipt = wire.call(
        "deliver_receipt",
        json!({"session_ref":session,"request_key":"envelope"}),
    );
    assert_eq!(content(&receipt)["native_receipt"]["sender"], sender);
    for (field, change) in [
        ("name", "renamed.txt"),
        ("data_base64", "UQ=="),
        ("mime_type", "text/csv"),
    ] {
        let mut different = create.clone();
        different["attachments"][0][field] = json!(change);
        let conflict = wire.call("session_create", different);
        assert_eq!(conflict["result"]["resultType"], "complete", "{conflict}");
        // Conflicting replays are rejected at admission, before a task exists.
        assert_eq!(conflict["result"]["isError"], true, "{conflict}");
        assert!(conflict["result"].get("taskId").is_none(), "{conflict}");
        let denied = &conflict["result"]["structuredContent"];
        assert_eq!(denied["code"], "idempotency_conflict", "{conflict}");
        assert_eq!(denied["effect"], "none", "{conflict}");
        assert_eq!(denied["retry"], "forbidden", "{conflict}");
        let mut different = action.clone();
        different["attachments"][0][field] = json!(change);
        assert_eq!(
            wire.call("deliver_message", different)["result"]["structuredContent"]["code"],
            "idempotency_conflict"
        );
    }
    let mut reversed = action.clone();
    reversed["attachments"].as_array_mut().unwrap().reverse();
    assert_eq!(
        wire.call("deliver_message", reversed)["result"]["structuredContent"]["code"],
        "idempotency_conflict"
    );
    let mut text_only = action;
    text_only.as_object_mut().unwrap().remove("attachments");
    assert_eq!(
        wire.call("deliver_message", text_only)["result"]["structuredContent"]["code"],
        "idempotency_conflict"
    );

    let sends = fixture.native_calls("sendMessage");
    assert_eq!(fixture.native_calls("createSession").len(), 1);
    assert_eq!(sends.len(), 3);
    for (send, caption) in sends.iter().zip(["", "caption", ""]) {
        assert_eq!(send["id"], "created-native");
        assert_eq!(send["message"]["text"], caption);
        assert_eq!(
            send["files"],
            json!([
                [
                    "note.txt",
                    "text/plain",
                    "3d6124c0105928e47dd1a8dcdacb48e9a0b229a4ad56e7b97b3bebd2b0340c28"
                ],
                [
                    "raw.bin",
                    "application/octet-stream",
                    "06eb7d6a69ee19e5fbdf749018d3d2abfa04bcbd1365db312eb86dc7169389b8"
                ]
            ])
        );
    }
    let db = Connection::open(&fixture.db).unwrap();
    for marker in [
        "data_base64",
        "note.txt",
        files()[0]["data_base64"].as_str().unwrap(),
    ] {
        let persisted: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM tasks WHERE instr(result_json, ?1)>0) OR EXISTS(SELECT 1 FROM intents WHERE instr(payload_hash, ?1)>0 OR instr(native_receipt, ?1)>0)",
            [marker], |r| r.get(0),
        ).unwrap();
        assert!(!persisted, "attachment material in the generic ledger");
    }
}

#[test]
fn attachments_lost_receipt_is_never_resubmitted_on_restart() {
    let fixture = Fixture::new();
    let profile = fixture.profile("zai", "uploads");
    let create = json!({"instance_ref":"uploads","prompt":"lose receipt","attachments":files(),"request_key":"lost-first"});
    let mut wire = Wire::open(&profile);
    let parent = task_id(&wire.call("session_create", create.clone())).to_owned();
    drop(wire);
    let mut wire = Wire::open(&profile);
    assert_eq!(task_id(&wire.call("session_create", create)), parent);
    let body = task_body(&mut wire, &parent);
    assert_eq!(body["prompt"]["effect"], "unknown", "{body}");
    let mut action = json!({"session_ref":body["create"]["session_ref"],"mode":"queue","request_key":"lost-next","message":"lose receipt","attachments":files()});
    let held = wire.call("deliver_message", action.clone());
    assert_eq!(
        held["result"]["structuredContent"]["code"], "delivery_blocked",
        "{held}"
    );
    // The unresolved first prompt fences that session. Exercise a lost
    // ordinary delivery on an independently authorized native session.
    let registered = wire.call("session_register", json!({"instance_ref":"uploads","native_session_id":"existing-native","request_key":"register"}));
    action["session_ref"] = content(&registered)["session_ref"].clone();
    let child = task_id(&wire.call("deliver_message", action.clone())).to_owned();
    drop(wire);
    let mut wire = Wire::open(&profile);
    assert_eq!(
        task_id(&wire.call("deliver_message", action.clone())),
        child
    );
    assert_eq!(task_body(&mut wire, &child)["effect"], "unknown");
    let mut changed = action;
    changed["attachments"][0]["data_base64"] = json!("UQ==");
    assert_eq!(
        wire.call("deliver_message", changed)["result"]["structuredContent"]["code"],
        "idempotency_conflict"
    );
    assert_eq!(fixture.native_calls("createSession").len(), 1);
    let sends = fixture.native_calls("sendMessage");
    assert_eq!(
        sends
            .iter()
            .map(|send| send["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["created-native", "existing-native"]
    );
}

#[test]
fn attachments_aggregate_limit_survives_the_stdio_and_ahap_frames() {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use herder::domain::attachment::MAX_ATTACHMENT_BYTES;

    let fixture = Fixture::new();
    let mut wire = Wire::open(&fixture.profile("chatgpt", "uploads"));
    let registered = wire.call("session_register", json!({"instance_ref":"uploads","native_session_id":"existing-native","request_key":"register"}));
    let mut send = json!({
        "session_ref":content(&registered)["session_ref"],"mode":"queue","message":"","request_key":"size",
        "attachments":[
            {"name":"limit.bin","mime_type":"application/octet-stream","data_base64":STANDARD.encode(vec![0xff; MAX_ATTACHMENT_BYTES])},
            {"name":"extra.bin","mime_type":"application/octet-stream","data_base64":"eA=="}
        ]
    });
    let refused = wire.call("deliver_message", send.clone());
    assert_eq!(
        refused["result"]["structuredContent"]["code"], "invalid_attachments",
        "{refused}"
    );
    assert!(fixture.native_calls("sendMessage").is_empty());
    send["attachments"].as_array_mut().unwrap().pop();
    let admitted = wire.call("deliver_message", send);
    assert_eq!(
        task_body(&mut wire, task_id(&admitted))["outcome"],
        "confirmed"
    );
    assert_eq!(fixture.native_calls("sendMessage").len(), 1);
}

#[test]
fn attachments_need_valid_bytes_both_capability_markers_and_session_grants() {
    for instance in ["uploads", "flag-only", "direct-only"] {
        let fixture = Fixture::new();
        let mut wire = Wire::open(&fixture.profile("chatgpt", instance));
        let mut input = files();
        let code = if instance == "uploads" {
            input[0]["data_base64"] = json!("invalid!");
            "invalid_attachments"
        } else {
            "attachments_unsupported"
        };
        let create = wire.call("session_create", json!({"instance_ref":instance,"prompt":"caption","attachments":input,"request_key":"refused"}));
        assert_eq!(
            create["result"]["structuredContent"]["code"], code,
            "{create}"
        );
        let registered = wire.call("session_register", json!({"instance_ref":instance,"native_session_id":"existing-native","request_key":"registration"}));
        let mut send = json!({"session_ref":content(&registered)["session_ref"],"mode":"queue","message":"caption","attachments":input,"request_key":"refused"});
        let refused = wire.call("deliver_message", send.clone());
        assert_eq!(
            refused["result"]["structuredContent"]["code"], code,
            "{refused}"
        );
        send["attachments"] = files();
        send["session_ref"] = json!("foreign-session");
        let denied = wire.call("deliver_message", send);
        assert_eq!(
            denied["result"]["structuredContent"]["code"], "session_grant_required",
            "{denied}"
        );
        assert!(fixture.native_calls("createSession").is_empty());
        assert!(fixture.native_calls("sendMessage").is_empty());
        let intents: i64 = Connection::open(&fixture.db)
            .unwrap()
            .query_row(
                "SELECT count(*) FROM intents WHERE request_key='refused'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(intents, 0);
    }
}
