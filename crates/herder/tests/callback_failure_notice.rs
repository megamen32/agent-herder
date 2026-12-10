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
