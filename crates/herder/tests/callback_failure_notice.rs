use herder::{
    application::completion::{
        CompletionCore, OutboxItem, OutboxStore, ParentSinkError, deliver_due,
    },
    domain::{address::SessionRef, completion::ChildCompletion},
    store::Writer,
};
use serde_json::json;
use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
};

struct Store(PathBuf);
impl OutboxStore for Store {
    fn look<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        self.read(f)
    }
    fn read<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        Ok(f(Writer::open_file(&self.0).map_err(|_| "unavailable")?))
    }
    fn settle<T>(&self, f: impl FnOnce(Writer) -> T) -> Result<T, &'static str> {
        self.read(f)
    }
}

#[test]
fn overdue_callback_notifies_parent_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite");
    let writer = Writer::create_file(&path).unwrap();
    let now = Cell::new(1_000);
    let event = ChildCompletion {
        event_id: "turn".into(),
        child: SessionRef("child".into()),
        parent: Some(SessionRef("callback-parent:opencode:host:session".into())),
        confirmed: true,
        parent_stopped: false,
    };
    CompletionCore::new(writer, || now.get())
        .accept_payload(&event, json!({"message":"result"}))
        .unwrap();
    let store = Store(path);
    let notifications = RefCell::new(Vec::new());
    let mut send = |item: &OutboxItem| {
        if item.payload["kind"] == "callback_delivery_failure" {
            notifications
                .borrow_mut()
                .push(item.payload["message"].clone());
            Ok(Some(json!({"outcome":"confirmed"})))
        } else {
            Err(ParentSinkError::unknown("delivery_unconfirmed"))
        }
    };
    deliver_due(&store, || now.get(), &mut send, |_| {});
    assert!(notifications.borrow().is_empty());
    now.set(301_001);
    deliver_due(&store, || now.get(), &mut send, |_| {});
    deliver_due(&store, || now.get(), &mut send, |_| {});
    assert_eq!(notifications.borrow().len(), 1);
    assert!(
        notifications.borrow()[0]
            .as_str()
            .unwrap()
            .starts_with("[herder callback]")
    );
}

#[test]
fn configured_warning_deadline_is_used() {
    const CHILD: &str = "HERDER_TEST_CALLBACK_TIMEOUT_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "configured_warning_deadline_is_used"])
            .env(CHILD, "1")
            .env("HERDER_CALLBACK_FAILURE_MINUTES", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite");
    let writer = Writer::create_file(&path).unwrap();
    let now = Cell::new(1_000);
    let event = ChildCompletion {
        event_id: "turn".into(),
        child: SessionRef("child".into()),
        parent: Some(SessionRef("callback-parent:opencode:host:session".into())),
        confirmed: true,
        parent_stopped: false,
    };
    CompletionCore::new(writer, || now.get())
        .accept_payload(&event, json!({"message":"result"}))
        .unwrap();
    let store = Store(path);
    let notices = Cell::new(0);
    let mut send = |item: &OutboxItem| {
        if item.payload["kind"] == "callback_delivery_failure" {
            notices.set(notices.get() + 1);
            Ok(Some(json!({"outcome":"confirmed"})))
        } else {
            Err(ParentSinkError::unknown("delivery_unconfirmed"))
        }
    };
    deliver_due(&store, || now.get(), &mut send, |_| {});
    now.set(60_999);
    deliver_due(&store, || now.get(), &mut send, |_| {});
    assert_eq!(notices.get(), 0);
    now.set(61_000);
    // One pass writes the notice after its sends, the next one sends it.
    deliver_due(&store, || now.get(), &mut send, |_| {});
    deliver_due(&store, || now.get(), &mut send, |_| {});
    assert_eq!(notices.get(), 1);
}

#[test]
fn failed_callback_reports_the_error() {
    use herder::application::completion::{outbox_key, outbox_status};
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite");
    let writer = Writer::create_file(&path).unwrap();
    let event = ChildCompletion {
        event_id: "failed-turn".into(),
        child: SessionRef("child".into()),
        parent: Some(SessionRef("callback-parent:opencode:host:session".into())),
        confirmed: true,
        parent_stopped: false,
    };
    CompletionCore::new(writer, || 1_000)
        .accept_payload(&event, json!({"message":"result"}))
        .unwrap();
    let store = Store(path.clone());
    deliver_due(
        &store,
        || 1_000,
        |_| Err(ParentSinkError::unknown("callback_parent_unknown")),
        |_| {},
    );
    let connection = rusqlite::Connection::open(&path).unwrap();
    let status = outbox_status(&connection, &outbox_key("child", "failed-turn")).unwrap();
    assert_eq!(status["state"], "failed");
    assert_eq!(status["last_error"], "callback_parent_unknown");
}

#[test]
fn ambiguous_route_is_retried_after_it_recovers() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite");
    let writer = Writer::create_file(&path).unwrap();
    let event = ChildCompletion {
        event_id: "turn".into(),
        child: SessionRef("child".into()),
        parent: Some(SessionRef("callback-parent:opencode:host:session".into())),
        confirmed: true,
        parent_stopped: false,
    };
    CompletionCore::new(writer, || 1_000)
        .accept_payload(&event, json!({"message":"result"}))
        .unwrap();
    let store = Store(path);
    let calls = Cell::new(0);
    let mut send = |_: &OutboxItem| {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            Err(ParentSinkError::unknown("ambiguous_callback_route"))
        } else {
            Ok(Some(json!({"outcome":"confirmed"})))
        }
    };
    assert_eq!(deliver_due(&store, || 1_000, &mut send, |_| {}), 0);
    assert_eq!(deliver_due(&store, || 2_001, &mut send, |_| {}), 1);
    assert_eq!(calls.get(), 2);
}

#[test]
fn ten_consecutive_callbacks_reopen_the_outbox_for_both_parent_types() {
    use herder::application::{
        claude_web_parent::{ClaudeWebParent, CloudSessionSender},
        completion::{ParentSink, outbox_key, outbox_status},
        completion_message::render,
    };
    use serde_json::Value;

    struct Claude(RefCell<Vec<String>>);
    impl CloudSessionSender for Claude {
        fn send_message(
            &self,
            session: &str,
            message: &str,
            _key: &str,
        ) -> Result<Value, ParentSinkError> {
            assert!(message.starts_with("[herder callback]"));
            self.0.borrow_mut().push(message.to_owned());
            Ok(json!({"ok":true,"session_id":session}))
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite");
    drop(Writer::create_file(&path).unwrap());
    let store = Store(path.clone());
    let claude = Claude(RefCell::new(Vec::new()));
    let opencode = RefCell::new(Vec::new());
    for index in 0..10 {
        let child = format!("session:child-{index}");
        let event = ChildCompletion {
            event_id: "turn".into(),
            child: SessionRef(child.clone()),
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
        let text = render(&child, "native", None, "completed", Some("done"), None);
        CompletionCore::new(Writer::open_file(&path).unwrap(), || 1_000)
            .accept_payload(&event, json!({"message":text}))
            .unwrap();
        let sent = deliver_due(
            &store,
            || 1_000,
            |item| {
                if item.parent.0.starts_with("claude-web:") {
                    ClaudeWebParent {
                        session_id: "session_fake",
                        sender: &claude,
                    }
                    .send(item)
                } else {
                    let message = item.payload["message"].as_str().unwrap();
                    assert!(message.starts_with("[Herder]"));
                    opencode.borrow_mut().push(message.to_owned());
                    Ok(Some(json!({"outcome":"confirmed"})))
                }
            },
            |_| {},
        );
        assert_eq!(sent, 1);
        let connection = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(
            outbox_status(&connection, &outbox_key(&child, "turn")).unwrap()["state"],
            "acked"
        );
    }
    assert_eq!(claude.0.borrow().len(), 5);
    assert_eq!(opencode.borrow().len(), 5);
}
