//! A send into a running turn is stored under a hash that covers that turn.
//! When the adapter then refuses before writing anything, the caller must hear
//! "nothing was sent", or a letter is lost: nobody repeats an unknown outcome.
use super::*;
use herder::{
    application::scoped_stop::{mcp_deliver::ScopedDeliverApplication, mcp_task_server::ScopedTaskServer},
    domain::adapter::{NativeSessionReader, Observation, ReadError, SessionActivity, SessionSnapshot},
};
use serde_json::json;

struct Running(FixtureReader);

impl NativeSessionReader for Running {
    async fn snapshot(&self, address: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        let mut seen = self.0.snapshot(address).await?;
        seen.activity = SessionActivity::Busy { turn_id: "turn-now".into() };
        seen.capabilities[0].name = "deliver.current".into();
        Ok(seen)
    }
    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        self.0.reconcile(receipt).await
    }
}

#[tokio::test]
async fn a_refusal_in_a_running_turn_says_that_nothing_was_sent() {
    let f = Fixture::new();
    create(&f);
    let mut allowed = grants();
    allowed.push(Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("issued".into())),
        action: Action::Read,
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let reader = Running(FixtureReader { target: address(), reads: AtomicUsize::new(0), db: f.db.clone() });
    let authority = Arc::new(f.authority());
    let app = ScopedDeliverApplication::new(
        authority.clone(),
        address().instance,
        allowed.clone(),
        Arc::new(reader),
        Arc::new(NotSent { calls: calls.clone() }),
        "9999-12-31T23:59:59Z".into(),
    )
    .unwrap();
    let server = ScopedTaskServer::new(identity(), allowed, authority, Arc::new(app));
    let ask = || {
        catalog::dispatch(
            "deliver_message",
            json!({"session_ref":"issued","message":"letter","mode":"current","request_key":"letter-1"}),
        )
        .unwrap()
    };
    let answer = server.panel_call(ask()).await.unwrap();
    assert_eq!(answer.is_error, Some(true));
    let said = answer.structured_content.unwrap();
    assert_eq!((&said["code"], &said["effect"]), (&json!("adapter_refused"), &json!("none")), "{said}");
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// The report of a child is sent the same way. While the refusal looked like a
/// lost confirmation, the outbox asked the same finished key until it aged out.
#[tokio::test]
async fn a_refused_child_report_says_that_its_key_is_spent() {
    let f = Fixture::new();
    create(&f);
    let mut allowed = grants();
    allowed.push(Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("issued".into())),
        action: Action::Read,
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let reader = Running(FixtureReader { target: address(), reads: AtomicUsize::new(0), db: f.db.clone() });
    let authority = Arc::new(f.authority());
    let app = ScopedDeliverApplication::new(
        authority.clone(),
        address().instance,
        allowed.clone(),
        Arc::new(reader),
        Arc::new(NotSent { calls: calls.clone() }),
        "9999-12-31T23:59:59Z".into(),
    )
    .unwrap();
    let server = ScopedTaskServer::new(identity(), allowed, authority, Arc::new(app));
    let parent = SessionRef("issued".into());
    for (key, sends) in [("report", 1), ("report:resend-1", 2)] {
        let answer = server.callback_deliver(&parent, key, "done", catalog::DeliveryMode::Current).await;
        assert_eq!(answer, Err("stored_send_refused"), "{key}");
        assert_eq!(calls.load(Ordering::SeqCst), sends, "{key}");
    }
}
