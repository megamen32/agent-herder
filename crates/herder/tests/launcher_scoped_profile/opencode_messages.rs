use super::*;

#[test]
fn fixture_scope_retry_requires_no_effect_and_stable_wait_key() {
    use serde_json::json;
    let keyed = json!({"request_key":"same-admission"});
    let none = json!({"code":"scope_unavailable","effect":"none"});
    let unknown = json!({"code":"scope_unavailable","effect":"unknown"});
    let denied = json!({"code":"unauthorized","effect":"none"});
    let migration = json!({"code":"legacy_migration_unavailable","effect":"none"});
    let authority_busy = json!({"code":"authority_busy","effect":"none"});
    let cases = [
        ("automation_get", json!({}), none.clone(), true),
        ("deliver_receipt", json!({}), none.clone(), true),
        ("wait_register", keyed.clone(), none.clone(), true),
        ("wait_register", json!({}), none.clone(), false),
        ("wait_register", keyed.clone(), unknown.clone(), false),
        ("automation_get", json!({}), unknown, false),
        ("wait_register", keyed.clone(), denied, false),
        ("deliver", keyed.clone(), none, false),
        ("automation_wait_status", json!({}), migration, true),
        (
            "session_register",
            keyed.clone(),
            authority_busy.clone(),
            true,
        ),
        ("session_register", json!({}), authority_busy, false),
        (
            "session_register",
            keyed,
            json!({"code":"authority_busy","effect":"unknown"}),
            false,
        ),
    ];
    let actual: Vec<_> = cases
        .iter()
        .map(|(name, args, content, _)| fixture_retryable_scope_busy(name, args, content))
        .collect();
    let expected: Vec<_> = cases.iter().map(|(_, _, _, expected)| *expected).collect();
    assert_eq!(actual, expected);
}

#[test]
fn native_opencode_messages_resolve_authorized_session_url() {
    use serde_json::json;
    let f = Fixture::new();
    let (_server, mut owner, session) = start_opencode_fixture(&f);
    let result = call_opencode_fixture(
        &mut owner.0,
        "session_messages",
        json!({
            "session_ref":"https://agent.bezrabotnyi.com/#/session/opencode%3Ases_Interrupted"
        }),
    );
    assert_eq!(result["session_ref"], session);
    assert_eq!(result["page"]["messages"][0]["text"], "fixture work");
    for reference in [
        "https://wrong.example/#/session/opencode%3Ases_Interrupted",
        "https://agent.bezrabotnyi.com/#/session/codex%3Ases_Interrupted",
        "https://agent.bezrabotnyi.com/#/session/opencode%3Ases_Unknown",
    ] {
        let denied = call_opencode_fixture(
            &mut owner.0,
            "session_messages",
            json!({"session_ref": reference}),
        );
        assert_eq!(denied["code"], "unauthorized", "{denied}");
    }
}

#[test]
fn native_opencode_status_reports_callback_delivery() {
    use herder::{
        application::completion::CompletionCore,
        domain::{address::SessionRef, completion::ChildCompletion},
    };
    use serde_json::json;
    let f = Fixture::new();
    let (_server, mut owner, session) = start_opencode_fixture(&f);
    let child = session.as_str().unwrap();
    let event = ChildCompletion {
        event_id: "turn-fixture".into(),
        child: SessionRef(child.into()),
        parent: Some(SessionRef(
            "callback-parent:opencode:local:ses_parent".into(),
        )),
        confirmed: true,
        parent_stopped: false,
    };
    let now = std::cell::Cell::new(100);
    let mut core = CompletionCore::new(Writer::open_file(&f.db).unwrap(), || now.get());
    core.accept_payload(&event, json!({"message":"fixture"})).unwrap();
    let result = call_opencode_fixture(
        &mut owner.0,
        "session_status",
        json!({"session_ref":session}),
    );
    assert_eq!(result["callbacks"][0]["state"], "queued", "{result}");
    assert_eq!(result["callbacks"][0]["delivery_outcome"], "waiting", "{result}");
    assert_eq!(result["callbacks"][0]["attempts"], 0, "{result}");
    let lease = core.acquire_lease(&event, 100).unwrap();
    let error = herder::application::completion::ParentSinkError::unknown("offline");
    assert!(core.release(&event, lease, &error).unwrap());
    let retry = call_opencode_fixture(&mut owner.0, "session_status", json!({"session_ref":session}));
    let callback = &retry["callbacks"][0];
    assert_eq!(callback["state"], "queued");
    assert_eq!(callback["delivery_outcome"], "retrying");
    assert_eq!(callback["last_error"], "offline");
    now.set(callback["next_try"].as_u64().unwrap());
    let lease = core.acquire_lease(&event, 100).unwrap();
    assert!(core.complete(&event, lease, Some(json!({"outcome":"confirmed"}))).unwrap());
    drop(core);
    let done = call_opencode_fixture(&mut owner.0, "session_status", json!({"session_ref":session}));
    let callback = &done["callbacks"][0];
    assert_eq!(callback["target"], "callback-parent:opencode:local:ses_parent");
    assert_eq!(callback["state"], "acked");
    assert_eq!(callback["delivery_outcome"], "delivered");
    assert_eq!(callback["attempts"], 2);
    assert!(callback["next_try"].is_null());
}

#[test]
fn native_opencode_messages_can_read_last_assistant() {
    use serde_json::json;
    let f = Fixture::new();
    fs::write(f.root.join("assistant-history"), "").unwrap();
    fs::write(f.root.join("assistant-only"), "").unwrap();
    let (_server, mut owner, session) = start_opencode_fixture(&f);
    let result = call_opencode_fixture(
        &mut owner.0,
        "session_messages",
        json!({
            "session_ref":session,"cursor":"last_assistant"
        }),
    );
    assert_eq!(
        result["page"]["messages"][0]["text"], "fixture answer",
        "{result}"
    );
}

#[test]
fn native_opencode_messages_include_partial_assistant_without_content() {
    use serde_json::json;
    let f = Fixture::new();
    fs::write(f.root.join("partial-message-history"), "").unwrap();
    let (_server, mut owner, session) = start_opencode_fixture(&f);
    let result = call_opencode_fixture(
        &mut owner.0,
        "session_messages",
        json!({"session_ref":session}),
    );
    assert_eq!(
        result["page"]["messages"][1]["id"], "partial-answer",
        "{result}"
    );
    assert_eq!(result["page"]["messages"][1]["text"], "");
}

#[test]
fn native_opencode_messages_reject_another_sessions_history() {
    use serde_json::json;
    let f = Fixture::new();
    fs::write(f.root.join("foreign-message-history"), "").unwrap();
    let (_server, mut owner, session) = start_opencode_fixture(&f);
    let result = call_opencode_fixture(
        &mut owner.0,
        "session_messages",
        json!({"session_ref":session}),
    );
    assert_eq!(result["code"], "source_unavailable", "{result}");
}

#[test]
fn native_opencode_large_history_is_read_page_by_page() {
    use serde_json::json;
    let f = Fixture::new();
    fs::write(f.root.join("large-stream-history"), "").unwrap();
    let (_server, mut owner, session) = start_opencode_fixture(&f);
    let mut cursor: Option<String> = None;
    for index in 0..20 {
        let result = call_opencode_fixture(
            &mut owner.0,
            "session_messages",
            json!({
                "session_ref":session,"cursor":cursor
            }),
        );
        assert_eq!(
            result["page"]["messages"][0]["id"],
            format!("stream-{index}"),
            "{result}"
        );
        cursor = result["page"]["next_cursor"].as_str().map(str::to_owned);
        assert_eq!(cursor.is_some(), index < 19);
    }
}

#[test]
fn native_opencode_ten_sessions_deliver_callbacks_and_read_full_history() {
    use herder::{
        application::{
            claude_web_parent::{ClaudeWebParent, CloudSessionSender},
            completion::{
                CompletionCore, OutboxItem, OutboxStore, ParentSink, ParentSinkError, deliver_due,
            },
            completion_message::render,
        },
        domain::{address::SessionRef, completion::ChildCompletion},
    };
    use serde_json::{Value, json};
    use std::cell::Cell;

    struct Store(PathBuf);
    impl OutboxStore for Store {
        fn read<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
            Ok(f(Writer::open_file(&self.0).map_err(|_| "unavailable")?))
        }
        fn settle<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
            self.read(f)
        }
    }
    struct Claude<'a>(&'a Cell<usize>);
    impl CloudSessionSender for Claude<'_> {
        fn send_message(
            &self,
            session: &str,
            message: &str,
            _: &str,
        ) -> Result<Value, ParentSinkError> {
            assert!(message.starts_with("[herder callback]"));
            self.0.set(self.0.get() + 1);
            Ok(json!({"ok":true,"session_id":session}))
        }
    }
    let claude = Cell::new(0);
    let opencode = Cell::new(0);
    for index in 0..10 {
        let f = Fixture::new();
        fs::write(f.root.join("large-history"), "").unwrap();
        let (_server, mut owner, session) =
            start_opencode_fixture_with_id(&f, &format!("ses_Callback{index}"));
        let mut cursor: Option<String> = None;
        let mut texts = Vec::new();
        loop {
            let result = call_opencode_fixture(
                &mut owner.0,
                "session_messages",
                json!({"session_ref":session,"cursor":cursor}),
            );
            texts.extend(
                result["page"]["messages"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|message| message["text"].as_str().unwrap().to_owned()),
            );
            cursor = result["page"]["next_cursor"].as_str().map(str::to_owned);
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(
            texts,
            (0..101)
                .map(|index| format!("stable-{index}"))
                .collect::<Vec<_>>()
        );
        let child = session.as_str().unwrap();
        let event = ChildCompletion {
            event_id: "turn".into(),
            child: SessionRef(child.into()),
            parent: Some(SessionRef(
                if index % 2 == 0 {
                    "claude-web:session_fake"
                } else {
                    "callback-parent:opencode:host:session"
                }
                .into(),
            )),
            confirmed: true,
            parent_stopped: false,
        };
        let outbox = f.root.join("test-outbox.sqlite");
        let message = render(child, "native", None, "completed", Some("done"), None);
        CompletionCore::new(Writer::create_file(&outbox).unwrap(), || 1_000)
            .accept_payload(&event, json!({"message":message}))
            .unwrap();
        let sent = deliver_due(
            &Store(outbox),
            || 1_000,
            |item: &OutboxItem| {
                if item.parent.0.starts_with("claude-web:") {
                    ClaudeWebParent {
                        session_id: "session_fake",
                        sender: &Claude(&claude),
                    }
                    .send(item)
                } else {
                    assert!(
                        item.payload["message"]
                            .as_str()
                            .unwrap()
                            .starts_with("[Herder]")
                    );
                    opencode.set(opencode.get() + 1);
                    Ok(Some(json!({"outcome":"confirmed"})))
                }
            },
            |_| {},
        );
        assert_eq!(sent, 1);
    }
    assert_eq!((claude.get(), opencode.get()), (5, 5));
}

#[test]
fn native_opencode_oversized_message_is_returned_in_fragments() {
    use serde_json::json;
    let f = Fixture::new();
    fs::write(f.root.join("oversized-history"), "").unwrap();
    let (_server, mut owner, session) = start_opencode_fixture(&f);
    let mut cursor: Option<String> = None;
    let mut total = 0;
    loop {
        let result = call_opencode_fixture(
            &mut owner.0,
            "session_messages",
            json!({"session_ref":session,"cursor":cursor}),
        );
        let text = result["page"]["messages"][0]["text"]
            .as_str()
            .expect("message fragment");
        assert!(text.len() <= 4 * 1024 * 1024);
        assert!(text.bytes().all(|byte| byte == b'x'));
        total += text.len();
        cursor = result["page"]["next_cursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(total, 16 * 1024 * 1024 + 1);
}

#[test]
fn native_opencode_fragment_cursor_rejects_a_changed_page() {
    use serde_json::json;
    let f = Fixture::new();
    fs::write(f.root.join("oversized-history"), "").unwrap();
    let (_server, mut owner, session) = start_opencode_fixture(&f);
    let first = call_opencode_fixture(
        &mut owner.0,
        "session_messages",
        json!({"session_ref":session}),
    );
    let cursor = first["page"]["next_cursor"].as_str().unwrap();
    fs::write(f.root.join("history-changed"), "").unwrap();
    let next = call_opencode_fixture(
        &mut owner.0,
        "session_messages",
        json!({"session_ref":session,"cursor":cursor}),
    );
    assert_eq!(next["code"], "source_unavailable");
}

#[test]
fn native_opencode_paged_history_keeps_per_message_size_limit() {
    use serde_json::json;
    let f = Fixture::new();
    fs::write(f.root.join("oversized-paged-history"), "").unwrap();
    let (_server, mut owner, session) = start_opencode_fixture(&f);
    let result = call_opencode_fixture(
        &mut owner.0,
        "session_messages",
        json!({"session_ref":session}),
    );
    assert_eq!(result["page"]["messages"][0]["text"], "first");
    let cursor = result["page"]["next_cursor"].as_str().unwrap();
    let next = call_opencode_fixture(
        &mut owner.0,
        "session_messages",
        json!({"session_ref":session,"cursor":cursor}),
    );
    assert_eq!(
        next["page"]["messages"][0]["text"].as_str().unwrap().len(),
        2 * 1024 * 1024
    );
    assert!(next["page"]["next_cursor"].is_string());
}

#[test]
fn native_opencode_message_cursor_rejects_changed_snapshot() {
    use serde_json::json;
    let f = Fixture::new();
    fs::write(f.root.join("large-history"), "").unwrap();
    let (_server, mut owner, session) = start_opencode_fixture(&f);
    let first = call_opencode_fixture(
        &mut owner.0,
        "session_messages",
        json!({"session_ref":session}),
    );
    assert_eq!(
        first["page"]["messages"].as_array().unwrap().len(),
        100,
        "{first}"
    );
    let cursor = first["page"]["next_cursor"].as_str().unwrap();
    assert_ne!(cursor, "history-page-2");
    let next = call_opencode_fixture(
        &mut owner.0,
        "session_messages",
        json!({"session_ref":session,"cursor":cursor}),
    );
    assert_eq!(next["page"]["messages"][0]["text"], "stable-100", "{next}");
    fs::write(f.root.join("history-changed"), "").unwrap();
    let changed = call_opencode_fixture(
        &mut owner.0,
        "session_messages",
        json!({"session_ref":session,"cursor":cursor}),
    );
    assert_eq!(changed["code"], "unsupported_cursor", "{changed}");
}

/// A workflow reads the answer of its turn together with the prompt. A turn of
/// many steps does not fit on one native page.
#[test]
fn a_workflow_reads_a_turn_longer_than_one_page_back_to_its_prompt() {
    use serde_json::json;
    // Newest first: 60 steps, 50 rows a page, so the prompt is on the second.
    let step = |i: i64| json!({"type":"assistant","id":format!("msg_Step{i}"),"time":{"created":1000 + i,"completed":1000 + i},
        "content":[{"type":"text","text":format!("step {i}")}],"finish":if i == 60 { "stop" } else { "tool-calls" }});
    let mut newest: Vec<_> = (1..=60).rev().map(step).collect();
    let mut oldest = newest.split_off(50);
    oldest.push(json!({"type":"user","id":"msg_Prompt","text":"long work","time":{"created":1000}}));
    let port = fake_opencode::start(move |request| {
        request.target.contains("/message").then(|| {
            let second = request.target.contains("cursor=second");
            let (rows, next) = if second { (&oldest, None) } else { (&newest, Some("second")) };
            (200, json!({"data":rows,"cursor":{"next":next}}))
        })
    });
    let f = Fixture::new();
    let (mut owner, session) = start_opencode_owner(&f, fake_opencode::SESSION, port);
    for cursor in ["workflow-turn:msg_Prompt", "workflow-turn"] {
        let read = call_opencode_fixture(
            &mut owner.0,
            "session_messages",
            json!({"session_ref":session,"cursor":cursor}),
        );
        let messages = read["page"]["messages"].as_array().unwrap();
        assert_eq!(messages[0]["text"], "step 60", "{cursor}");
        assert_eq!(messages.last().unwrap()["id"], "msg_Prompt", "{cursor}: {} rows", messages.len());
        assert_eq!(read["page"]["complete"], true, "{cursor}");
    }
}
