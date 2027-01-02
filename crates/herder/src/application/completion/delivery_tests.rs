use super::*;
use std::cell::Cell;

struct Store(std::path::PathBuf);
impl OutboxStore for Store {
    fn look<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        let writer = Writer::open_read_only(&self.0).map_err(|_| "unavailable")?;
        Ok(f(writer))
    }

    fn read<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        let writer = Writer::open_file(&self.0).map_err(|_| "unavailable")?;
        Ok(f(writer))
    }
    fn settle<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        let writer = Writer::open_file(&self.0).map_err(|_| "unavailable")?;
        Ok(f(writer))
    }
}

struct CountingStore {
    path: std::path::PathBuf,
    writer_sections: Cell<usize>,
}

impl OutboxStore for CountingStore {
    fn look<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        let writer = Writer::open_read_only(&self.path).map_err(|_| "unavailable")?;
        Ok(f(writer))
    }

    fn read<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        self.writer_sections.set(self.writer_sections.get() + 1);
        let writer = Writer::open_file(&self.path).map_err(|_| "unavailable")?;
        Ok(f(writer))
    }

    fn settle<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        self.writer_sections.set(self.writer_sections.get() + 1);
        let writer = Writer::open_file(&self.path).map_err(|_| "unavailable")?;
        Ok(f(writer))
    }
}

#[test]
fn unsettled_cloud_rows_use_no_writer_sections_in_a_delivery_pass() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("unsettled.sqlite");
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let event = ChildCompletion {
        event_id: "unsettled".into(),
        child: SessionRef("child".into()),
        parent: Some(SessionRef("claude-web:parent".into())),
        confirmed: true,
        parent_stopped: false,
    };
    let mut core = CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    core.accept_payload(&event, json!({"message":"already maybe delivered"})).unwrap();
    let lease = core.acquire_lease(&event, 1_000).unwrap();
    core.release(&event, lease, &ParentSinkError::unknown("delivery_unconfirmed")).unwrap();
    now.set(400_000);

    let store = CountingStore { path, writer_sections: Cell::new(0) };
    let sent = std::cell::RefCell::new(Vec::new());
    let mut pass = |expected_cloud_unsettled: usize| {
        now.set(now.get() + 100_000);
        store.writer_sections.set(0);
        let mut notes = Vec::new();
        deliver_due(&store, || now.get(), |item: &OutboxItem| {
            sent.borrow_mut().push(item.event_id.clone());
            Err(ParentSinkError::unknown("delivery_unconfirmed"))
        }, |line| notes.push(line));
        let expected = format!(
            "parent completion callback claim skipped: cloud_unsettled={expected_cloud_unsettled} parent_busy=0 not_claimed=0 unavailable=0"
        );
        let skips: Vec<_> = notes.iter().filter(|line| {
            line.starts_with("parent completion callback claim skipped:")
        }).collect();
        assert_eq!(skips, vec![&expected], "one reason-only summary per pass");
        store.writer_sections.get()
    };
    assert_eq!(pass(1), 1, "the overdue row gets its notice");
    assert_eq!(pass(1), 2, "the notice is claimed and settled once");
    // Its ambiguous receipt also fences the notice from another send.
    assert_eq!(pass(2), 0, "nothing is left that may be sent");
    assert_eq!(sent.borrow().len(), 1);
    assert!(sent.borrow()[0].starts_with("delivery-failure:"), "the row itself is never sent again");
}

#[test]
fn denied_admission_preserves_outbox_then_delivers_once() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("outbox.sqlite");
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    let event = ChildCompletion {
        event_id: "admission-fixture".into(),
        child: SessionRef("cloud-delivery:fixture".into()),
        parent: Some(SessionRef("claude-web:session_fixture".into())),
        confirmed: true,
        parent_stopped: false,
    };
    assert_eq!(
        open()
            .accept_delivery(
                &event,
                json!({"kind": "explicit_cloud_delivery", "message": "fixture"}),
            )
            .unwrap(),
        Admission::Accepted
    );
    let snapshot = || {
        let (revision, record) = open().load(&key(&event)).unwrap().unwrap();
        (revision, serde_json::to_value(record).unwrap())
    };
    let before = snapshot();
    let store = Store(path.clone());
    let sends = Cell::new(0);
    let mut send = |_: &OutboxItem| -> Result<Option<Value>, ParentSinkError> {
        sends.set(sends.get() + 1);
        Ok(Some(json!({"native_receipt_id": "fixture-receipt"})))
    };
    let mut notes = Vec::new();
    assert_eq!(
        deliver_due_if(&store, || now.get(), |_, _| false, &mut send, |line| notes.push(line)),
        0
    );
    assert!(notes.iter().any(|line| line.contains("claim skipped")));
    assert!(!notes.iter().any(|line| line.contains("fixture")));
    assert_eq!(sends.get(), 0);
    assert_eq!(snapshot(), before);
    assert_eq!(
        deliver_due_if(&store, || now.get(), |_, _| true, &mut send, |_| {}),
        1
    );
    assert_eq!(sends.get(), 1);
    let (_, finished) = snapshot();
    assert_eq!(finished["attempts"], 1);
    assert_eq!(finished["finished"], true);
    assert_eq!(finished["receipt"]["native_receipt_id"], "fixture-receipt");
    assert_eq!(
        deliver_due_if(&store, || now.get(), |_, _| true, &mut send, |_| {}),
        0
    );
    assert_eq!(sends.get(), 1);
}

#[test]
fn each_due_row_is_sent_once_and_a_retry_after_backoff_never_duplicates() {
    let path = std::env::temp_dir().join(format!(
        "herder-outbox-worker-{}-{}.sqlite",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    let event = |turn: &str| ChildCompletion {
        event_id: turn.into(),
        child: SessionRef("child".into()),
        parent: Some(SessionRef("callback-parent:openchamber:h:ses_1".into())),
        confirmed: true,
        parent_stopped: false,
    };
    let lost = event("lost");
    let refused = event("refused");
    let unroutable = event("unroutable");
    let mut core = open();
    core.accept_payload(&lost, json!({"message":"a"})).unwrap();
    core.accept_payload(&refused, json!({"message":"b"}))
        .unwrap();
    core.accept_payload(&unroutable, json!({"message":"c"}))
        .unwrap();
    let queued = outbox_status(core.writer.connection(), &outbox_key("child", "lost")).unwrap();
    assert_eq!(queued["state"], "queued");
    let store = Store(path.clone());
    let sends = Cell::new(0);
    let mut send = |item: &OutboxItem| match item.event_id.as_str() {
        // The first answer is lost after the parent accepted the message.
        "lost" if sends.get() == 0 => {
            sends.set(sends.get() + 1);
            Err(ParentSinkError::unknown("delivery_unconfirmed"))
        }
        "lost" => {
            // A retry meets the stored intent of the same key: no second submit.
            Ok(Some(
                json!({"outcome":"confirmed","native_receipt_id":"msg_1"}),
            ))
        }
        "refused" => {
            sends.set(sends.get() + 1);
            Ok(Some(
                json!({"outcome":"confirmed","native_receipt_id":"msg_2"}),
            ))
        }
        _ => Err(ParentSinkError::unknown("no_callback_route")),
    };
    let mut notes = Vec::new();
    assert_eq!(
        deliver_due(&store, || now.get(), &mut send, |line| notes.push(line)),
        1
    );
    let status = |turn: &str| {
        let core = open();
        let (key, record) = core.load(&outbox_key("child", turn)).unwrap().unwrap();
        (key, record.finished, record.receipt.clone())
    };
    // "lost": released with back-off, nothing finished; "refused": delivered once.
    assert!(!status("lost").1);
    assert_eq!(status("lost").2, None);
    let failed = outbox_status(core.writer.connection(), &outbox_key("child", "lost")).unwrap();
    assert_eq!(failed["state"], "queued");
    assert_eq!(failed["last_error"], "delivery_unconfirmed");
    assert_eq!(failed["last_attempt_at"], 100);
    assert_eq!(status("refused").2.unwrap()["native_receipt_id"], "msg_2");
    let acked = outbox_status(core.writer.connection(), &outbox_key("child", "refused")).unwrap();
    assert_eq!(acked["state"], "acked");
    // A route can return after a temporary outage, so retain the row.
    let unroutable = status("unroutable");
    assert!(!unroutable.1);
    let failed =
        outbox_status(core.writer.connection(), &outbox_key("child", "unroutable")).unwrap();
    assert_eq!(failed["state"], "queued");
    assert_eq!(failed["last_error"], "no_callback_route");
    assert!(
        notes
            .iter()
            .any(|line| line.contains("unconfirmed: delivery_unconfirmed"))
    );
    assert!(
        notes
            .iter()
            .any(|line| line.contains("unconfirmed: no_callback_route"))
    );
    // Before the back-off elapses nothing is sent.
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 0);
    assert_eq!(sends.get(), 2);
    now.set(100_000);
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 1);
    assert!(status("lost").1);
    // Every row is closed: a further pass touches nothing.
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 0);
    assert_eq!(sends.get(), 2);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn openchamber_sender_is_served_by_the_opencode_binding_of_its_host() {
    let peer = |harness: &str, host: &str| crate::mcp::catalog::DeliveryPeer {
        host_id: host.into(),
        harness: harness.into(),
        native_session_id: "ses_1".into(),
    };
    configure_callback_delivery(
        vec![
            CallbackRoute {
                host: "h".into(),
                harness: "opencode".into(),
            },
            CallbackRoute {
                host: "h".into(),
                harness: "codex".into(),
            },
        ],
        None,
    );
    assert_eq!(
        callback_route(&peer("openchamber", "h")).unwrap().harness,
        "opencode"
    );
    assert_eq!(
        callback_route(&peer("opencode", "h")).unwrap().harness,
        "opencode"
    );
    assert_eq!(
        callback_route(&peer("codex", "h")).unwrap().harness,
        "codex"
    );
    assert_eq!(
        callback_route(&peer("claude", "h")),
        Err("no_callback_route")
    );
    assert_eq!(
        callback_route(&peer("openchamber", "other")),
        Err("no_callback_route")
    );
    assert_eq!(callback_message_prefix(), "");
}

#[test]
fn descriptor_reports_the_callback_of_a_child_from_the_ledger() {
    configure_callback_delivery(
        vec![CallbackRoute {
            host: "h".into(),
            harness: "opencode".into(),
        }],
        None,
    );
    let path = std::env::temp_dir().join(format!(
        "herder-callback-descriptor-{}-{}.sqlite",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let mut writer = Writer::create_file(&path).unwrap();
    let parent = json!({"callback_disabled":false,"created_by_session":{"hostId":"h","harness":"openchamber","nativeSessionId":"ses_1"},"parent_session":null,"first_delivered_by_session":null,"created_by_label":null});
    writer.connection_mut().execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,'created_by',?2,1,'1')", rusqlite::params![json!(["attribution","session:c"]).to_string(), parent.to_string()]).unwrap();
    writer.connection_mut().execute("INSERT INTO tasks(task_id,principal,status,created_at,updated_at) VALUES ('create-prompt-task:t','owner','prepared','n','n')", []).unwrap();
    writer.connection_mut().execute("INSERT INTO intents(intent_id,task_id,principal,target,request_key,payload_hash,state,native_receipt,created_at,updated_at,retain_until) VALUES ('create-prompt-intent:t','create-prompt-task:t','owner','session:c','create-prompt:t','sha','admitted',?1,'n','n','9999')", rusqlite::params![json!({"native_id":"turn-1"}).to_string()]).unwrap();
    let none = json!({"callback_disabled":false,"created_by_session":null,"parent_session":null,"first_delivered_by_session":null,"created_by_label":null});
    writer.connection_mut().execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,'created_by',?2,1,'1')", rusqlite::params![json!(["attribution","session:none"]).to_string(), none.to_string()]).unwrap();
    let connection = writer.connection();
    let callback =
        callback_descriptor(connection, "session:c", Some("create-prompt-task:t")).unwrap();
    assert_eq!(callback["state"], "enrolled");
    assert_eq!(callback["key"], outbox_key("session:c", "turn-1"));
    assert_eq!(callback["parent"]["harness"], "openchamber");
    // The prompt is not admitted yet: no key, still enrolled.
    assert!(
        callback_descriptor(connection, "session:c", None)
            .unwrap()
            .get("key")
            .is_none()
    );
    // No parent named: the caller learns it instead of waiting for a message.
    assert_eq!(
        callback_descriptor(connection, "session:none", None).unwrap()["reason"],
        "no_parent"
    );
    drop(writer);
    std::fs::remove_file(path).unwrap();
}

#[test]
fn restart_and_unknown_preserve_the_original_wake_and_fence_stale_ack() {
    let path = std::env::temp_dir().join(format!(
        "herder-callback-{}-{}.sqlite",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    let event = ChildCompletion {
        event_id: "turn".into(),
        child: SessionRef("child".into()),
        parent: Some(SessionRef("parent".into())),
        confirmed: true,
        parent_stopped: false,
    };
    let mut core = open();
    assert_eq!(
        core.accept_payload(&event, json!({"message":"first"}))
            .unwrap(),
        Admission::Accepted
    );
    let stale = core.acquire_lease(&event, 2000).unwrap();
    drop(core);
    let mut core = open();
    assert!(core.acquire_lease(&event, 2000).is_err());
    now.set(2101);
    let retry = core.acquire_lease(&event, 2000).unwrap();
    assert_eq!(stale.item.request_key, retry.item.request_key);
    assert!(!core.complete(&event, stale, None).unwrap());
    assert!(
        core.release(&event, retry, &ParentSinkError::unknown("test"))
            .unwrap()
    );
    assert!(core.acquire_lease(&event, 2000).is_err());
    now.set(5000);
    assert_eq!(
        core.accept_payload(&event, json!({"message":"renamed"}))
            .unwrap(),
        Admission::Duplicate
    );
    let retry = core.acquire_lease(&event, 2000).unwrap();
    assert_eq!(retry.item.payload["message"], "first");
    assert!(
        core.complete(&event, retry, Some(json!("native receipt")))
            .unwrap()
    );
    assert!(open().acquire_lease(&event, 2000).is_err());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn busy_gate_is_not_logged_as_a_failed_notice_but_real_errors_are() {
    use super::deliver::overdue_notice_failure;
    assert!(overdue_notice_failure(Ok(Ok(()))).is_none());
    assert!(overdue_notice_failure(Err("callback_store_busy")).is_none());
    let line = overdue_notice_failure(Ok(Err(OutboxError::StoreUnavailable))).unwrap();
    assert!(line.contains("could not be queued") && line.contains("StoreUnavailable"));
    assert!(overdue_notice_failure(Err("other")).unwrap().ends_with("other"));
}

#[test]
fn busy_parent_is_probed_once_without_failure_notices_or_lost_rows() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("busy-parent.sqlite");
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    let make = |child: &str, parent: &str| ChildCompletion {
        event_id: "turn".into(),
        child: SessionRef(child.into()),
        parent: Some(SessionRef(parent.into())),
        confirmed: true,
        parent_stopped: false,
    };
    let events = [
        make("busy-child-1", "busy-parent"),
        make("busy-child-2", "busy-parent"),
        make("busy-child-3", "busy-parent"),
        make("idle-child", "idle-parent"),
    ];
    for event in &events {
        assert_eq!(
            open().accept_payload(event, json!({"message":"fixture"})).unwrap(),
            Admission::Accepted
        );
    }
    let store = Store(path.clone());
    let busy = Cell::new(true);
    let calls = Cell::new(0);
    let delivered = std::cell::RefCell::new(std::collections::BTreeSet::new());
    let mut send = |item: &OutboxItem| {
        calls.set(calls.get() + 1);
        assert_ne!(item.payload["kind"], "callback_delivery_failure");
        if item.parent.0 == "busy-parent" && busy.get() {
            Err(ParentSinkError::unknown("parent_busy"))
        } else {
            assert!(delivered.borrow_mut().insert(item.request_key.clone()));
            Ok(Some(json!({"outcome":"confirmed"})))
        }
    };
    let mut notes = Vec::new();
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |line| notes.push(line)), 1);
    assert_eq!(calls.get(), 2, "one probe per parent in a pass");
    assert!(notes.iter().any(|line| line.contains("parent_busy=2")));
    let status = |event: &ChildCompletion| {
        outbox_status(open().writer.connection(), &key(event)).unwrap()
    };
    let mut attempts: Vec<_> = events[..3].iter().map(|event| status(event)["attempts"].as_u64().unwrap()).collect();
    attempts.sort_unstable();
    assert_eq!(attempts, vec![0, 0, 1], "the skipped rows have no attempt");
    let probed = events[..3].iter().find(|event| status(event)["attempts"] == 1).unwrap();
    assert_eq!(status(probed)["last_attempt"]["outcome"], "retrying");
    assert_eq!(status(&events[3])["state"], "acked");
    assert!(events[..3].iter().all(|event| status(event)["retry_at"] == 30_100));
    now.set(1_100);
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 0);
    assert_eq!(calls.get(), 2);
    now.set(30_100);
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |line| notes.push(line)), 0);
    assert_eq!(calls.get(), 3);

    now.set(360_100);
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |line| notes.push(line)), 0);
    assert_eq!(calls.get(), 4);
    for event in &events[..3] {
        let failure = outbox_key(&event.child.0, &format!("delivery-failure:{}", key(event)));
        assert!(outbox_status(open().writer.connection(), &failure).is_none());
    }
    assert!(notes.iter().all(|line| !line.contains("unconfirmed")));

    busy.set(false);
    now.set(430_100);
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |line| notes.push(line)), 3);
    assert_eq!(delivered.borrow().len(), 4);
    assert!(events.iter().all(|event| status(event)["state"] == "acked"));
    now.set(500_100);
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 0);
    assert_eq!(calls.get(), 7);
}

#[test]
fn busy_siblings_stay_deferred_across_quick_passes_and_an_overdue_scan() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("busy-siblings.sqlite");
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    let events: Vec<_> = (0..5).map(|i| ChildCompletion {
        event_id: "turn".into(),
        child: SessionRef(format!("fixture-child-{i}")),
        parent: Some(SessionRef("fixture-parent".into())),
        confirmed: true,
        parent_stopped: false,
    }).collect();
    for event in &events {
        open().accept_payload(event, json!({"message":"fixture"})).unwrap();
    }
    let store = Store(path.clone());
    let calls = Cell::new(0);
    let mut send = |item: &OutboxItem| {
        assert_ne!(item.payload["kind"], "callback_delivery_failure");
        calls.set(calls.get() + 1);
        Err(ParentSinkError::unknown(PARENT_BUSY))
    };
    now.set(360_100);
    for offset in 0..5 {
        now.set(360_100 + offset * 1_000);
        assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 0);
    }
    assert_eq!(calls.get(), 1);
    for event in &events {
        let (_, record) = open().load(&key(event)).unwrap().unwrap();
        assert!(record.parent_busy);
        assert_eq!(record.ready_at, 390_100);
        let failure = outbox_key(&event.child.0, &format!("delivery-failure:{}", key(event)));
        assert!(outbox_status(open().writer.connection(), &failure).is_none());
    }
    now.set(390_100);
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 0);
    assert_eq!(calls.get(), 2);
}

#[test]
fn actual_failure_still_queues_an_overdue_notice() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("real-failure.sqlite");
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    let event = ChildCompletion {
        event_id: "turn".into(),
        child: SessionRef("failure-child".into()),
        parent: Some(SessionRef("failure-parent".into())),
        confirmed: true,
        parent_stopped: false,
    };
    open().accept_payload(&event, json!({"message":"fixture"})).unwrap();
    let store = Store(path.clone());
    let mut send = |_: &OutboxItem| Err(ParentSinkError::unknown("delivery_unconfirmed"));
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 0);
    let failure = outbox_key(&event.child.0, &format!("delivery-failure:{}", key(&event)));
    assert!(outbox_status(open().writer.connection(), &failure).is_none());
    now.set(360_100);
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 0);
    let status = outbox_status(open().writer.connection(), &failure).unwrap();
    assert_eq!(status["state"], "queued");
    assert_eq!(status["attempts"], 0);
}

fn bundle_event(child: &str) -> ChildCompletion {
    ChildCompletion {
        event_id: "turn".into(),
        child: SessionRef(child.into()),
        parent: Some(SessionRef("callback-parent:fixture:parent".into())),
        confirmed: true,
        parent_stopped: false,
    }
}

fn bundle_payload(message: &str) -> Value {
    json!({
        "message": message,
        "parent_peer": {"hostId":"fixture","harness":"fixture","nativeSessionId":"parent"}
    })
}

#[test]
fn ready_native_completions_share_one_message_and_notice_receipt() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("bundle.sqlite");
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    let events = [bundle_event("first"), bundle_event("second"), bundle_event("third")];
    for (index, event) in events.iter().enumerate() {
        now.set(100 + index as u64);
        open().accept_payload(event, bundle_payload(&event.child.0)).unwrap();
    }
    let notice = ChildCompletion {
        event_id: format!("delivery-failure:{}", key(&events[0])),
        ..events[0].clone()
    };
    let mut payload = bundle_payload("failure notice for first");
    payload["kind"] = json!("callback_delivery_failure");
    now.set(103);
    open().accept_payload(&notice, payload).unwrap();
    let store = Store(path.clone());
    let mut calls = Vec::new();
    deliver_due(&store, || now.get(), |item| {
        calls.push((item.request_key.clone(), item.payload["message"].as_str().unwrap().to_owned()));
        Ok(Some(json!({"outcome":"confirmed","native_receipt_id":"one"})))
    }, |_| {});
    assert_eq!(calls.len(), 1, "one wake for three completions and the redundant notice");
    assert_eq!(calls[0].1, "first\n\nsecond\n\nthird");
    for event in events.iter().chain(std::iter::once(&notice)) {
        let status = outbox_status(open().writer.connection(), &key(event)).unwrap();
        assert_eq!(status["state"], "acked");
        assert_eq!(status["receipt"]["native_receipt_id"], "one");
    }
    assert!(open().writer.list_settings("completion-bundle-v1","").unwrap().is_empty());
}

struct LostBundleSettle {
    store: Store,
    lose: Cell<bool>,
}

impl OutboxStore for LostBundleSettle {
    fn look<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        self.store.look(f)
    }

    fn read<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        self.store.read(f)
    }
    fn settle<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        if self.lose.get() {
            Err("fixture lost settle")
        } else {
            self.store.settle(f)
        }
    }
}

fn crash_bundle_fixture(close_member: bool) {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("bundle-crash.sqlite");
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    let events = [bundle_event("first"), bundle_event("second"), bundle_event("third")];
    for (index, event) in events.iter().enumerate() {
        now.set(100 + index as u64);
        open().accept_payload(event, bundle_payload(&event.child.0)).unwrap();
    }
    now.set(200);
    let store = LostBundleSettle { store: Store(path.clone()), lose: Cell::new(true) };
    let calls = std::cell::RefCell::new(Vec::new());
    let accepted = std::cell::RefCell::new(std::collections::BTreeSet::new());
    let mut send = |item: &OutboxItem| {
        calls.borrow_mut().push((item.request_key.clone(), item.payload["message"].as_str().unwrap().to_owned()));
        // Native idempotency: a repeated request key returns its original receipt.
        accepted.borrow_mut().insert(item.request_key.clone());
        Ok(Some(json!({"outcome":"confirmed","native_receipt_id":item.request_key})))
    };
    assert_eq!(deliver_due(&store, || now.get(), &mut send, |_| {}), 0);
    assert_eq!(calls.borrow().len(), 1, "one initial bundle before the lost settlement");
    let original = calls.borrow()[0].clone();
    assert_eq!(original.1, "first\n\nsecond\n\nthird");
    if close_member {
        // Simulate an independently closed member while the original receipt is unknown.
        let mut core = open();
        let k = key(&events[0]);
        let (revision, mut record) = core.load(&k).unwrap().unwrap();
        record.finished = true;
        record.receipt = Some(json!({"outcome":"closed"}));
        assert!(core.update(&k, revision, &record).unwrap());
    }
    now.set(300);
    let late = bundle_event("fourth");
    open().accept_payload(&late, bundle_payload("fourth")).unwrap();
    store.lose.set(false);
    now.set(200_000);
    deliver_due(&store, || now.get(), &mut send, |_| {});
    let calls = calls.borrow();
    assert_eq!(calls.len(), 3);
    assert_eq!(calls[1], original, "replay the exact old key and bytes");
    assert_eq!(calls[2], (key(&late), "fourth".into()), "late child stays a separate send");
    assert_eq!(accepted.borrow().len(), 2, "two distinct accepted native delivery keys");
    for (i, event) in events.iter().enumerate() {
        let status = outbox_status(open().writer.connection(), &key(event)).unwrap();
        if close_member && i == 0 {
            assert_eq!(status["receipt"]["outcome"], "closed");
        } else {
            assert_eq!(status["state"], "acked");
            assert_eq!(status["receipt"]["native_receipt_id"], original.0);
        }
    }
    assert_eq!(outbox_status(open().writer.connection(), &key(&late)).unwrap()["state"], "acked");
}

#[test]
fn lost_bundle_settlement_reuses_original_key_despite_new_ready_child() {
    crash_bundle_fixture(false);
}

#[test]
fn closed_member_does_not_change_the_replayed_bundle() {
    crash_bundle_fixture(true);
}

#[test]
fn missing_bundle_manifest_stays_unknown_without_rekey_or_repeat() {
    let temp = tempfile::TempDir::new().unwrap();
    let path = temp.path().join("missing-manifest.sqlite");
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    let events = [bundle_event("first"),bundle_event("second")];
    for event in &events {
        open().accept_payload(event,bundle_payload(&event.child.0)).unwrap();
    }
    let store = LostBundleSettle { store:Store(path.clone()), lose:Cell::new(true) };
    let calls = Cell::new(0);
    let mut send = |_: &OutboxItem| {
        calls.set(calls.get()+1);
        Ok(Some(json!({"outcome":"confirmed"})))
    };
    deliver_due(&store,||now.get(),&mut send,|_|{});
    assert_eq!(calls.get(),1);
    // Deliberately corrupt only this disposable fixture.
    open().writer.connection().execute("DELETE FROM settings WHERE scope='completion-bundle-v1'",[]).unwrap();
    store.lose.set(false);
    let mut notes = Vec::new();
    for time in [200_000,201_000,400_000] {
        now.set(time);
        assert_eq!(deliver_due(&store,||now.get(),&mut send,|line|notes.push(line)),0);
    }
    assert_eq!(calls.get(),1);
    assert_eq!(notes.iter().filter(|line|line.contains("manifest missing")).count(),1);
    for event in &events {
        let status = outbox_status(open().writer.connection(),&key(event)).unwrap();
        assert_eq!(status["state"],"unknown");
        assert_eq!(status["last_error"],"bundle_manifest_missing");
    }
}

#[test]
fn definite_busy_bundle_can_regroup_but_possible_single_cannot() {
    for busy in [true,false] {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("regroup.sqlite");
        drop(Writer::create_file(&path).unwrap());
        let now = Cell::new(100);
        let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
        let first = bundle_event("first");
        open().accept_payload(&first,bundle_payload("first")).unwrap();
        let second = bundle_event("second");
        if busy { now.set(101); open().accept_payload(&second,bundle_payload("second")).unwrap(); }
        let store = LostBundleSettle { store:Store(path.clone()), lose:Cell::new(!busy) };
        let calls = std::cell::RefCell::new(Vec::new());
        let mut send = |item:&OutboxItem| {
            let initial = calls.borrow().is_empty();
            calls.borrow_mut().push((item.request_key.clone(),item.payload["message"].as_str().unwrap().to_owned()));
            if initial && busy { Err(ParentSinkError::unknown(PARENT_BUSY)) } else { Ok(Some(json!({"outcome":"confirmed"}))) }
        };
        deliver_due(&store,||now.get(),&mut send,|_|{});
        assert_eq!(calls.borrow().len(),1);
        assert!(open().writer.list_settings("completion-bundle-v1","").unwrap().is_empty());
        now.set(200);
        let late = bundle_event("late");
        open().accept_payload(&late,bundle_payload("late")).unwrap();
        store.lose.set(false);
        now.set(200_000);
        deliver_due(&store,||now.get(),&mut send,|_|{});
        let calls = calls.borrow();
        if busy {
            assert_eq!(calls.len(),2);
            assert_ne!(calls[0].0,calls[1].0);
            assert_eq!(calls[1].1,"first\n\nsecond\n\nlate");
        } else {
            assert_eq!(calls.len(),3);
            assert_eq!(calls[0],calls[1],"unknown single retries its own key and bytes");
            assert_eq!(calls[2],(key(&late),"late".into()));
        }
        assert!(open().writer.list_settings("completion-bundle-v1","").unwrap().is_empty());
    }
}

/// A stored refusal answers its key forever: four reports retried it hundreds of
/// times on 28.12 and never reached their parent.
#[test]
fn a_proven_refusal_is_sent_again_under_a_new_key_and_a_lost_answer_is_not() {
    for (code, children, fresh) in [
        ("stored_send_refused", 1, true),
        ("stored_send_refused", 2, true),
        ("delivery_unconfirmed", 1, false),
        ("delivery_unconfirmed", 2, false),
    ] {
        let temp = tempfile::TempDir::new().unwrap();
        let path = temp.path().join("resend.sqlite");
        drop(Writer::create_file(&path).unwrap());
        let now = Cell::new(100);
        for child in ["first", "second"].iter().take(children) {
            CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get())
                .accept_payload(&bundle_event(child), bundle_payload(child))
                .unwrap();
        }
        let store = Store(path);
        let answered = std::cell::RefCell::new(Vec::<String>::new());
        let mut send = |item: &OutboxItem| {
            let mut keys = answered.borrow_mut();
            keys.push(item.request_key.clone());
            if keys.len() < 3 { Err(ParentSinkError::unknown(code)) } else { Ok(Some(json!({"outcome":"confirmed"}))) }
        };
        for at in [100, 100_000, 200_000, 300_000] {
            now.set(at);
            deliver_due(&store, || now.get(), &mut send, |_| {});
        }
        let keys = answered.borrow();
        assert_eq!(keys.len(), 3, "{code} {children}: {keys:?}");
        let distinct: std::collections::HashSet<_> = keys.iter().collect();
        assert_eq!(distinct.len(), if fresh { 3 } else { 1 }, "{code} {children}: {keys:?}");
    }
}
