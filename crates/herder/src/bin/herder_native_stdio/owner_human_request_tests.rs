//! Outer smoke for ordinary questions with options: a fake ChatGPT chat asks
//! through human_request_create, the owner answers in the inbox, the answer
//! reaches that chat exactly once, also over a restart between keeping the
//! answer and its receipt. A secret question stays read-only.
use super::*;
use herder::{
    application::{
        human_request::{ChoiceInput, Kind},
        scoped_stop::{BoundedFreshRootCreate, ScopeGenerationIssuer},
        target::{CreateRequest, CreateResult, RegistryUnavailable, SessionRefIssuer},
        target_gate::acquire_pinned,
    },
    auth::identity::{Action, PrincipalId, PrivateResource, VerifiedPrincipal},
    domain::{
        adapter::{NativeReceipt, Observation, ReadError, SessionSnapshot, SubmitError},
        address::{InstanceRef, NodeRef, SessionAddress},
    },
    mcp::transport::ApplicationFuture,
    store::Writer,
};
use rusqlite::{Connection, functions::FunctionFlags};
use std::{
    collections::BTreeMap,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    sync::{Mutex, atomic::{AtomicBool, Ordering}},
};

const NATIVE: &str = "native-chat";

struct Creator(SessionAddress);
impl BoundedFreshRootCreate for Creator {
    fn instance(&self) -> &InstanceRef { &self.0.instance }
    fn create_root_bounded(&self, _: &str, _: &str) -> std::result::Result<SessionAddress, SubmitError> { Ok(self.0.clone()) }
}
struct Issuer;
impl SessionRefIssuer for Issuer {
    fn issue(&self) -> std::result::Result<SessionRef, RegistryUnavailable> { Ok(SessionRef("chat".into())) }
}
impl ScopeGenerationIssuer for Issuer {
    fn issue(&self) -> std::result::Result<String, ()> { Ok("scope-chat".into()) }
}
struct NoRead;
impl herder::domain::adapter::NativeSessionReader for NoRead {
    async fn snapshot(&self, _: &SessionAddress) -> std::result::Result<SessionSnapshot, ReadError> { panic!("no native read") }
    async fn reconcile(&self, _: &NativeReceipt) -> std::result::Result<Observation, ReadError> { panic!("no reconcile") }
}

/// The ordinary ChatGPT chat behind deliver_message: keyed sends, receipts.
#[derive(Default)]
struct Chat {
    sent: Mutex<BTreeMap<String, Vec<String>>>,
    unavailable: AtomicBool,
    receipts_lost: AtomicBool,
}
impl ApplicationPort for Chat {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let fail = || Some(CallToolResult::structured_error(json!({"code":"delivery_unavailable"})));
            match request {
                Request::Deliver(Deliver::Session { request_key, message, session_ref, .. }) => {
                    assert_eq!(session_ref, "chat");
                    if self.unavailable.load(Ordering::SeqCst) { return fail(); }
                    self.sent.lock().unwrap().entry(request_key).or_default().push(message);
                    Some(CallToolResult::structured(json!({"ok":true})))
                }
                Request::Deliver(Deliver::Receipt { request_key, session_ref, .. }) => {
                    let found = self.sent.lock().unwrap().contains_key(&request_key);
                    // Sent, but its receipt never comes back before herder stops.
                    if found && self.receipts_lost.load(Ordering::SeqCst) { return fail(); }
                    Some(CallToolResult::structured(if found {
                        json!({"found":true,"state":"confirmed","session_ref":session_ref,"request_key":request_key,
                            "target":{"native_session_id":NATIVE},"native_receipt":{"native_id":"m1"}})
                    } else { json!({"found":false}) }))
                }
                other => panic!("unexpected {other:?}"),
            }
        })
    }
}

struct Stand { _dir: tempfile::TempDir, policy: OwnerPolicy, authority: ScopedAuthority, chat: Chat }

impl Stand {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
        let (db, gate) = (root.join("state.db"), root.join("gate"));
        drop(Writer::create_file(&db).unwrap());
        let c = Connection::open(&db).unwrap();
        c.create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8, |_| Ok(1)).unwrap();
        c.execute_batch(include_str!("../../store/migration_v1_v2.sql")).unwrap();
        c.execute_batch(include_str!("../../store/migration_v2_v3.sql")).unwrap();
        drop(c);
        let file = std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&gate).unwrap();
        let m = file.metadata().unwrap();
        let guard = acquire_pinned(&gate, m.dev(), m.ino()).unwrap();
        assert!(Writer::open_file(&db).unwrap().initialize_fresh_stop_authority(&guard, "generation", "now").unwrap());
        drop(guard);
        let instance = InstanceRef { node: NodeRef("node".into()), instance_id: "chatgpt-1".into() };
        let policy = OwnerPolicy { callback_cache: Default::default(), existing_sessions: Vec::new(), principal: PrincipalId("alice".into()),
            harness: "chatgpt".into(), instance: instance.clone(), generation: "generation".into(), db, gate, semantic_profile: None };
        let authority = ScopedAuthority::new(policy.db.clone(), policy.gate.clone(), policy.generation.clone()).unwrap();
        let grants = [Grant { principal: PrincipalId("alice".into()), action: Action::Write,
            resource: PrivateResource::Resource(format!("instance:{}", serde_json::to_string(&instance).unwrap())) }];
        let address = SessionAddress { instance, native_session_id: NATIVE.into() };
        let created = authority.create_fresh_root(&identity(), &grants, &Creator(address), &Issuer, &Issuer, CreateRequest {
            intent_id: "chat", task_id: "chat", request_key: "chat", specification: "fake ChatGPT chat", now: "now", retain_until: "later",
        }).unwrap();
        assert_eq!(created, CreateResult::Created(SessionRef("chat".into())));
        Self { _dir: dir, policy, authority, chat: Chat::default() }
    }
    async fn call(&self, op: HumanRequest) -> Result<Value> {
        handle(&identity(), op, &self.policy, &self.authority, SendMode::Start, &self.chat, &NoRead).await
    }
    fn target(&self) -> (String, String, String) {
        (self.policy.instance.instance_id.clone(), self.policy.instance.node.0.clone(), "chatgpt".into())
    }
    async fn list(&self) -> Vec<Value> {
        let (instance_ref, host_id, harness) = self.target();
        let data = self.call(HumanRequest::ListForPanel { instance_ref, host_id, harness }).await.unwrap();
        data["questions"].as_array().unwrap().clone()
    }
    async fn deliver_kept(&self) -> Value {
        // The pause between tries has passed.
        Connection::open(self.policy.db.with_extension("human-requests.sqlite")).unwrap()
            .execute("UPDATE owner_deliveries SET next_at=0", []).unwrap();
        let (instance_ref, host_id, harness) = self.target();
        self.call(HumanRequest::DeliverKeptForPanel { instance_ref, host_id, harness }).await.unwrap()
    }
    async fn ask(&self, key: &str, question: &str, kind: Kind, options: Option<Vec<&str>>, free: Option<bool>) -> String {
        let options = options.map(|o| o.into_iter().map(|l| ChoiceInput::Label(l.into())).collect());
        let created = self.call(HumanRequest::Create { session_ref: Some("chat".into()), question: question.into(),
            request_key: key.into(), kind: Some(kind), incident_ref: None, options, multi: None, allow_free_text: free }).await;
        created.unwrap()["request"]["request_id"].as_str().unwrap().to_owned()
    }
    async fn answer(&self, id: &str, answers: &[&str]) -> Result<Value> {
        let (instance_ref, host_id, harness) = self.target();
        self.call(HumanRequest::AnswerForPanel { instance_ref, host_id, harness, session_ref: "chat".into(),
            native_session_id: NATIVE.into(), id: id.into(), answers: answers.iter().map(|a| a.to_string()).collect() }).await
    }
    fn sends(&self) -> Vec<String> { self.chat.sent.lock().unwrap().values().flatten().cloned().collect() }
}

fn identity() -> ConnectionIdentity {
    ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("alice".into()) }), None)
}

fn row<'a>(rows: &'a [Value], id: &str) -> Option<&'a Value> {
    rows.iter().find(|r| r["id"].as_str().is_some_and(|v| v.ends_with(id)))
}

#[tokio::test]
async fn a_chatgpt_question_with_options_is_answered_once_even_over_a_restart_and_a_secret_stays_read_only() {
    let stand = Stand::new();
    let pick = stand.ask("pick", "Какой\nцвет?", Kind::User, Some(vec!["Синий", "Красный"]), Some(false)).await;
    let secret = stand.ask("secret", "Пароль от стенда?", Kind::Secret, None, None).await;
    let plain = stand.ask("plain", "Ещё один вопрос?", Kind::User, None, None).await;
    let rows = stand.list().await;
    let open = row(&rows, &pick).unwrap();
    assert_eq!((open["read_only"].clone(), open["options"][0]["label"].clone()), (json!(false), json!("Синий")), "{open}");
    let legacy = row(&rows, &plain).unwrap();
    assert!(legacy["read_only"] == true && legacy["reply_in_chat"] == true, "{legacy}");
    let hidden = row(&rows, &secret).unwrap();
    assert!(hidden["read_only"] == true && hidden.get("question").is_none()
        && hidden.get("reply_in_chat").is_none(), "{hidden}");
    assert_eq!(stand.answer(&secret, &["x"]).await.err(), Some("protected_answer_channel"));

    // The chat is away: the answer is kept, not confirmed, and shown so.
    stand.chat.unavailable.store(true, Ordering::SeqCst);
    assert_eq!(stand.answer(&pick, &["Синий"]).await.unwrap()["status"], "submitted_unconfirmed");
    stand.chat.unavailable.store(false, Ordering::SeqCst);
    let rows = stand.list().await;
    let kept = row(&rows, &pick).expect("a kept answer stays visible");
    assert_eq!((kept["read_only"].clone(), kept["delivery"].clone()), (json!(true), json!("unconfirmed")));
    assert!(kept["question"].as_str().unwrap().starts_with("Ответ сохранён, доставка не подтверждена"));
    assert!(stand.sends().is_empty(), "the inbox read delivers nothing");

    // Sent, but the receipt is lost: herder restarts before confirming.
    stand.chat.receipts_lost.store(true, Ordering::SeqCst);
    let _ = stand.deliver_kept().await;
    assert_eq!(stand.sends().len(), 1);
    stand.chat.receipts_lost.store(false, Ordering::SeqCst);
    assert!(row(&stand.list().await, &pick).is_some(), "still not confirmed");
    assert_eq!(stand.deliver_kept().await["attempted"], 1);
    assert_eq!(stand.sends(), vec!["Ответ владельца на вопрос \"Какой цвет?\": Синий".to_owned()], "exactly once");
    let rows = stand.list().await;
    assert!(row(&rows, &pick).is_none(), "a confirmed answer leaves the inbox");
    assert_eq!(row(&rows, &secret).unwrap()["read_only"], true);
    assert_eq!(stand.deliver_kept().await["attempted"], 0);
    assert_eq!(stand.answer(&pick, &["Красный"]).await.unwrap()["status"], "already_closed");
    assert_eq!(stand.sends().len(), 1, "a late press sends nothing");

    // The owner's own words keep their line breaks.
    let free = stand.ask("free", "Что\nещё?", Kind::User, Some(vec!["Ничего"]), Some(false)).await;
    assert_eq!(stand.answer(&free, &["первое\nвторое"]).await, Err("unknown_option"), "free text is off for this one");
    let open = stand.ask("open", "Что\nещё?", Kind::User, None, Some(true)).await;
    assert_eq!(stand.answer(&open, &["первое\nвторое"]).await.unwrap()["status"], "resolved");
    assert!(stand.sends().contains(&"Ответ владельца на вопрос \"Что ещё?\": первое\nвторое".to_owned()));
}
