use super::*;

struct WatchdogControl(AtomicUsize);
#[tokio::test]
async fn manual_stop_can_retry_only_a_proven_unsent_watchdog_interrupt() {
    for (state, count) in [("not_sent", 1), ("unknown", 0), ("dispatching", 0)] {
        let f = Fixture::new("chatgpt");
        f.input("delivery", "owner", Some(&message("input")), true);
        let app = f.app("chatgpt");
        let control = WatchdogControl(AtomicUsize::new(0));
        app.authority
            .watchdog_interrupt_browser(
                &identity("owner"),
                &app.grants,
                &SessionRef("s".into()),
                &app.instance,
                "stall-continue:key",
                "now",
                "delivery",
                &control,
                None,
            )
            .unwrap();
        f.writer()
            .connection()
            .execute("UPDATE settings SET value_json=json_set(value_json,'$.state',?1) WHERE scope='stall:interrupt'", [state])
            .unwrap();
        stop(&app, "owner", "manual").await;
        stop(&app, "owner", "manual").await;
        assert_eq!(f.calls().len(), count, "{state}");
    }
}
impl BrowserInputInterrupt for WatchdogControl {
    fn input_message_id(&self, stored: &str) -> Option<String> {
        stored
            .strip_prefix("ahap-receipt:v1:")
            .and_then(|v| serde_json::from_str::<Value>(v).ok())
            .and_then(|v| v["native_id"].as_str().map(str::to_owned))
    }
    fn interrupt_input(&self, _: &SessionAddress, _: &str) -> InterruptAttempt {
        self.0.fetch_add(1, Ordering::SeqCst);
        InterruptAttempt::Interrupted
    }
}

#[test]
fn watchdog_stop_then_release_cancels_reserved_continue() {
    use crate::application::scoped_stop::{scope_held, wait_automation};
    let f = Fixture::new("chatgpt");
    f.input("delivery", "owner", Some(&message("input")), true);
    let app = f.app("chatgpt");
    let control = WatchdogControl(AtomicUsize::new(0));
    let key = "stall-continue:test";
    let call = || {
        app.authority.watchdog_interrupt_browser(
            &identity("owner"),
            &app.grants,
            &SessionRef("s".into()),
            &app.instance,
            key,
            "now",
            "delivery",
            &control,
            None,
        )
    };
    assert_eq!(call().unwrap(), InterruptDisposition::InterruptAcknowledged);
    let db = f.writer();
    let c = db.connection();
    let binding = ReceiptBinding {
        intent_id: "next",
        principal: "owner",
        target_ref: "s",
        request_key: key,
        address: &f.address,
    };
    assert!(!scope_held(c, &binding).unwrap());
    c.execute("INSERT INTO humanstop_holds(scope_ref,reason,created_at) VALUES('session:s','human','now')", []).unwrap();
    wait_automation::cancel_for_stop(c, "session:s", "now").unwrap();
    c.execute("UPDATE humanstop_holds SET released_at='later'", [])
        .unwrap();
    assert!(scope_held(c, &binding).unwrap());
    assert!(call().is_err());
    assert_eq!(control.0.load(Ordering::SeqCst), 1);
}

#[test]
fn watchdog_interrupt_obeys_fences_and_is_idempotent() {
    let f = Fixture::new("chatgpt");
    f.input("delivery", "owner", Some(&message("input")), true);
    let app = f.app("chatgpt");
    let control = WatchdogControl(AtomicUsize::new(0));
    let session = SessionRef("s".into());
    let call = || {
        app.authority.watchdog_interrupt_browser(
            &identity("owner"),
            &app.grants,
            &session,
            &app.instance,
            "watchdog-key",
            "now",
            "delivery",
            &control,
            None,
        )
    };
    f.writer().connection().execute("INSERT INTO humanstop_holds(scope_ref,reason,created_at) VALUES('session:s','human','now')", []).unwrap();
    assert!(call().is_err());
    assert_eq!(control.0.load(Ordering::SeqCst), 0);
    f.writer()
        .connection()
        .execute("UPDATE humanstop_holds SET released_at='later'", [])
        .unwrap();
    assert_eq!(call().unwrap(), InterruptDisposition::InterruptAcknowledged);
    assert_eq!(call().unwrap(), InterruptDisposition::InterruptAcknowledged);
    assert_eq!(control.0.load(Ordering::SeqCst), 1);
    let db = f.writer();
    let active: i64 = db
        .connection()
        .query_row(
            "SELECT count(*) FROM humanstop_holds WHERE released_at IS NULL",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(active, 0);
    db.connection()
        .execute(
            "UPDATE humanstop_holds SET released_at=NULL, reason='human-later'",
            [],
        )
        .unwrap();
    assert!(call().is_err());
    assert_eq!(control.0.load(Ordering::SeqCst), 1);
    db.connection()
        .execute("UPDATE humanstop_holds SET released_at='later'", [])
        .unwrap();
    let requests =
        crate::application::human_request::Store::open(&f.dir.join("state.human-requests.sqlite"))
            .unwrap();
    requests
        .create(
            &crate::application::human_request::Scope {
                principal: "other".into(),
                generation: "generation".into(),
                instance: "profile".into(),
                session_ref: "s".into(),
                native_session_id: f.address.native_session_id.clone(),
            },
            "human-question",
            &crate::application::human_request::Question {
                kind: Default::default(),
                question: "Need a decision".into(),
                incident_ref: None,
                choices: Default::default(),
            },
        )
        .unwrap();
    assert!(call().is_err());
    assert_eq!(control.0.load(Ordering::SeqCst), 1);
}
