use super::*;
use herder::application::scoped_stop::{InterruptAttempt, mcp_stop::BrowserInputInterrupt};

const KEY: &str = r#"["m1","Продолжить разработку PR 1"]"#;
const LABEL: &str = "Продолжить разработку PR 1";

/// What the owner's adapter reports about the chat tab.
#[derive(Clone, Copy, PartialEq)]
enum Page {
    /// A finished turn ending in the handoff button.
    Pending,
    Running,
    /// No tab shows the chat.
    Unobserved,
}

struct Browser {
    page: Mutex<Page>,
    can_click: AtomicBool,
    observes: AtomicUsize,
    clicks: Mutex<Vec<String>>,
}

impl BrowserInputInterrupt for Browser {
    fn handoff_observe(&self, address: &SessionAddress) -> Option<Value> {
        self.observes.fetch_add(1, Ordering::SeqCst);
        let (status, handoff) = match *self.page.lock().unwrap() {
            Page::Pending => ("idle", serde_json::json!({"key":KEY,"text":LABEL,"kind":"continue"})),
            Page::Running => ("running", Value::Null),
            Page::Unobserved => return None,
        };
        Some(serde_json::json!({"id": address.native_session_id, "status": status, "handoff": handoff}))
    }
    fn handoff_click(&self, address: &SessionAddress, key: &str) -> Option<Value> {
        self.clicks.lock().unwrap().push(key.to_owned());
        Some(serde_json::json!({"id": address.native_session_id, "key": key, "clicked": true, "confirmed": null}))
    }
    fn handoff_click_supported(&self) -> bool {
        self.can_click.load(Ordering::SeqCst)
    }
    fn input_message_id(&self, id: &str) -> Option<String> {
        Some(id.into())
    }
    fn interrupt_input(&self, _: &SessionAddress, _: &str) -> InterruptAttempt {
        InterruptAttempt::DefinitelyNotSent
    }
}

struct Fixture {
    owner: Arc<Owner>,
    browser: Arc<Browser>,
}

/// A ChatGPT owner whose chat received one delivery, so it is a handoff candidate.
async fn fixture(can_click: bool) -> Fixture {
    let mut o = Owner::new("handoff");
    o.source = Arc::new(DependencySource::new(
        o.store.authority(),
        o.instance.clone(),
        "chatgpt".into(),
        PrincipalId("alice".into()),
        Owner::grants_for(&o.instance),
        o.policy.clone(),
        o.native.clone(),
    ));
    let deliver: Arc<dyn ApplicationPort> = Arc::new(
        ScopedDeliverApplication::new(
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
        .with_policy(o.policy.clone()),
    );
    let result = deliver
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
    let owner = Arc::new(o);
    let browser = Arc::new(Browser {
        page: Mutex::new(Page::Pending),
        can_click: AtomicBool::new(can_click),
        observes: AtomicUsize::new(0),
        clicks: Mutex::new(vec![]),
    });
    Fixture { owner, browser }
}

impl Fixture {
    /// One owner tick. No stall targets are configured, so only the handoff watcher acts.
    async fn tick(&self) {
        let app: Arc<WaitAutomationApplication> = Arc::new(
            WaitAutomationApplication::new(
                self.owner.source.clone(),
                registry(&[&self.owner]),
                Arc::new(RefuseDeliver) as Arc<dyn ApplicationPort>,
                catalog::DeliveryMode::Start,
                Arc::new(ScopedReceiptReconciler::new(
                    self.owner.store.authority(),
                    self.owner.native.clone(),
                )),
                self.owner.policy.clone(),
            )
            .with_stall_watchdog(self.browser.clone(), Some("[]")),
        );
        AutomationTick::tick(app.as_ref(), &identity()).await;
    }
    fn show(&self, page: Page) {
        *self.browser.page.lock().unwrap() = page;
    }
    fn due(&self) {
        self.owner.store.change(
            "UPDATE settings SET value_json=json_set(value_json,'$.due',0) WHERE scope LIKE '%\"handoff\"%'",
        );
    }
    fn state(&self) -> Value {
        let raw: String = Connection::open(&self.owner.store.db)
            .unwrap()
            .query_row(
                "SELECT value_json FROM settings WHERE scope LIKE '%\"handoff\"%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str(&raw).unwrap()
    }
    /// Questions created for the chat, and how many of them still wait for a human.
    fn questions(&self) -> (usize, usize) {
        Connection::open(self.owner.store.db.with_extension("human-requests.sqlite"))
            .unwrap()
            .query_row(
                "SELECT count(*), coalesce(sum(receipt IS NULL), 0) FROM requests",
                [],
                |r| Ok((r.get::<_, usize>(0)?, r.get::<_, usize>(1)?)),
            )
            .unwrap()
    }
    fn clicks(&self) -> usize {
        self.browser.clicks.lock().unwrap().len()
    }
}

/// The watcher never delivers text, so a delivery port that fails loudly is enough.
struct RefuseDeliver;
impl ApplicationPort for RefuseDeliver {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        _: catalog::Request,
    ) -> herder::mcp::transport::ApplicationFuture<'a> {
        Box::pin(async { panic!("the handoff watcher must not deliver messages") })
    }
}

#[tokio::test]
async fn handoff_watcher_clicks_once_backs_off_when_the_chat_runs_and_asks_when_it_cannot_click() {
    let f = fixture(true).await;
    // One exact key is clicked once; the next look waits for the click to take effect.
    f.tick().await;
    assert_eq!((f.clicks(), f.questions()), (1, (0, 0)));
    assert_eq!(f.browser.clicks.lock().unwrap().as_slice(), [KEY]);
    let state = f.state();
    assert_eq!((state["key"].as_str(), state["attempts"].as_u64()), (Some(KEY), Some(1)));
    f.tick().await;
    assert_eq!(f.clicks(), 1, "before the next look is due nothing is clicked again");

    // The click started the next turn: nothing more to click, and the attempts are forgotten.
    f.show(Page::Running);
    f.due();
    f.tick().await;
    assert_eq!(f.clicks(), 1);
    let state = f.state();
    assert_eq!((state["key"].as_str(), state["attempts"].as_u64()), (None, Some(0)));

    // Without a transport that can click, the human is asked once, not spammed.
    f.show(Page::Pending);
    f.browser.can_click.store(false, Ordering::SeqCst);
    f.due();
    f.tick().await;
    assert_eq!((f.clicks(), f.questions()), (1, (1, 1)));
    f.due();
    f.tick().await;
    assert_eq!((f.clicks(), f.questions()), (1, (1, 1)), "the open question already covers the handoff");

    // Once the chat moved on by hand, the question is closed and never blocks the chat again.
    f.show(Page::Running);
    f.due();
    f.tick().await;
    assert_eq!(f.questions(), (1, 0), "the unanswered question is withdrawn");
}

#[tokio::test]
async fn handoff_watcher_keeps_its_budget_through_a_lost_look_and_asks_once_after_three_clicks() {
    let f = fixture(true).await;
    f.tick().await;
    assert_eq!(f.clicks(), 1);
    // A chat that could not be observed keeps the attempts made for the same button.
    f.show(Page::Unobserved);
    f.due();
    f.tick().await;
    let state = f.state();
    assert_eq!((state["key"].as_str(), state["attempts"].as_u64()), (Some(KEY), Some(1)));
    f.show(Page::Pending);
    for attempt in 2..=3 {
        f.due();
        f.tick().await;
        assert_eq!(f.clicks(), attempt, "click {attempt}");
        assert_eq!(f.questions().0, 0, "no question before the last attempt");
    }
    f.due();
    f.tick().await;
    assert_eq!((f.clicks(), f.questions()), (3, (1, 1)), "never a fourth click");
    f.due();
    f.tick().await;
    assert_eq!((f.clicks(), f.questions()), (3, (1, 1)));
    let question: String = Connection::open(f.owner.store.db.with_extension("human-requests.sqlite"))
        .unwrap()
        .query_row("SELECT question FROM requests", [], |r| r.get(0))
        .unwrap();
    assert!(question.contains(LABEL) && question.contains("3 раза"), "{question}");
}
