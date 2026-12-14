use super::*;
use herder::application::scoped_stop::{InterruptAttempt, mcp_stop::BrowserInputInterrupt};

struct Browser(AtomicUsize);
impl BrowserInputInterrupt for Browser {
    fn watchdog_observe(&self, _: &SessionAddress) -> Option<Value> {
        Some(serde_json::json!({"status":"running","assistant":"unchanged"}))
    }
    fn input_message_id(&self, id: &str) -> Option<String> {
        Some(id.into())
    }
    fn interrupt_input(&self, _: &SessionAddress, _: &str) -> InterruptAttempt {
        self.0.fetch_add(1, Ordering::SeqCst);
        InterruptAttempt::Interrupted
    }
}

#[tokio::test]
async fn watchdog_tick_restarts_three_times_then_asks_once() {
    let mut o = Owner::new("stall");
    o.source = Arc::new(DependencySource::new(
        o.store.authority(),
        o.instance.clone(),
        "chatgpt".into(),
        PrincipalId("alice".into()),
        Owner::grants_for(&o.instance),
        o.policy.clone(),
        o.native.clone(),
    ));
    let initial = ScopedDeliverApplication::new(
        o.store.authority(),
        o.instance.clone(),
        Owner::grants_for(&o.instance),
        o.native.clone(),
        o.native.clone(),
        "9999-12-31T23:59:59Z".into(),
    )
    .unwrap()
    .with_delivery_mode(SendMode::Start)
    .unwrap()
    .with_policy(o.policy.clone());
    let result = initial
        .call(
            &identity(),
            catalog::Request::Deliver(catalog::Deliver::Session {
                settings: None,
                attachments: None,
                session_ref: o.session.clone(),
                message: "start".into(),
                mode: catalog::DeliveryMode::Start,
                request_key: "first".into(),
                sender: None,
                expected_turn: None,
            }),
        )
        .await;
    assert_eq!(o.native.submits.load(Ordering::SeqCst), 1, "{result:?}");
    let browser = Arc::new(Browser(AtomicUsize::new(0)));
    let tick = || {
        Arc::try_unwrap(o.app(registry(&[&o])))
            .ok()
            .unwrap()
            .with_stall_watchdog(
                browser.clone(),
                Some(r#"[{"session_ref":"session-stall"}]"#),
            )
    };
    tick().tick(&identity()).await;
    tick().tick(&identity()).await;
    assert_eq!(browser.0.load(Ordering::SeqCst), 0);
    for n in [1, 2, 3, 3, 3] {
        o.store.change("UPDATE settings SET value_json=json_set(value_json,'$.due',0,'$.at',1,'$.last_restart',1) WHERE setting_key='session-stall' AND scope LIKE '%\"stall\"%'");
        tick().tick(&identity()).await;
        assert_eq!(browser.0.load(Ordering::SeqCst), n);
        assert_eq!(o.native.submits.load(Ordering::SeqCst), n + 1);
    }
    let c = Connection::open(o.store.db.with_extension("human-requests.sqlite")).unwrap();
    assert_eq!(
        c.query_row("SELECT count(*) FROM requests", [], |r| r
            .get::<_, usize>(0))
            .unwrap(),
        1
    );
}
