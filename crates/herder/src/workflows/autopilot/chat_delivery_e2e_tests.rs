//! The correction of a ChatGPT chat reaches it through herder: the production `tick_edge::settle` over a real
//! workflow store and a fake owner port. The chat record is the one production held on 23.12.2026, when the
//! leader's «continue» was handed out once, was not sent, and nobody repeated or named it. The list row has the shape
//! of the live `session_list`, the refusal is the recorded one.
use super::{
    ChatRecord, DiscoveryEdge, ask_queue::{Ask, Role}, ask_run, browser_tick, chat_run, edge, production_ask, production_edges, prompts, settings,
    tick::{Effect, Intent}, tick_edge, tick_loop::Account,
};
use crate::adapters::chatgpt::autopilot_loop::Phase;
use crate::adapters::chatgpt::passive::{ConversationSnapshot, PassiveError};
use crate::auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal};
use crate::application::automation_jobs::JobState;
use crate::mcp::{catalog, transport::{ApplicationFuture, ApplicationPort}};
use crate::workflows::{RelayLink, RelayOffReason, WorkflowApplication, WorkflowHost, callbacks::{WorkflowCallback, WorkflowCompletionReader}};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

pub(super) const CHAT: &str = "6b2bdec4-1e6c-83e8-ad6d-a419cc8e1728";
const SESSION: &str = "session:22f30b4f6afe721dcfee8a3103981ea5";
const SENT_ID: &str = "0d8c4f0e-0000-4000-8000-000000000001";
pub(super) const T0: u64 = 1_798_041_300_000;

/// What the owner answers to one deliver call.
pub(super) enum Answer {
    Refused,
    Unknown,
    Busy,
    Sent,
    /// A create that made the chat; its first message was refused with nothing sent.
    PromptRefused,
    /// A create that made the chat; nobody knows whether its first message was sent.
    PromptUnknown,
}

#[derive(Default)]
pub(super) struct Owner {
    pub(super) answers: Mutex<VecDeque<Answer>>,
    /// The list calls that time out.
    pub(super) failed_lists: Mutex<u32>,
    /// (session, request key, text) of every deliver call.
    pub(super) calls: Mutex<Vec<(String, String, String)>>,
    /// The sessions whose messages were read: the owner opens a tab for a chat that has none.
    pub(super) opened: Mutex<Vec<String>>,
    /// What the owner answers to one create call.
    pub(super) creates: Mutex<VecDeque<Answer>>,
    /// (instance, request key, prompt) of every create call.
    pub(super) created: Mutex<Vec<(String, String, String)>>,
    /// The model named by every deliver and create call.
    pub(super) models: Mutex<Vec<Option<String>>>,
}

fn recorded_refusal() -> Value {
    let recorded: Value = serde_json::from_str(include_str!("../../../tests/fixtures/chatgpt-runner/test_chat.deliver_message.json")).unwrap();
    recorded["result"].clone()
}

fn row(session: &str, chat: &str) -> Value {
    json!({"session_ref": session, "address": {"native_session_id": "chatgpt::draft%3Acd198202"}, "lastActivity": null,
        "native": {"meta": {"browserProvider": "chatgpt", "sourceRoute": format!("https://chatgpt.com/c/{chat}")}}})
}

impl ApplicationPort for Owner {
    fn call<'a>(&'a self, _identity: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            // Production reaches the owner through the fleet port: a call that port does not carry has no answer.
            crate::workflows::fleet_route::fleet_route(&request)?;
            match request {
                // The chat is on the second page of the list.
                catalog::Request::Sessions(catalog::Sessions::List { instance_ref, cursor, .. }) => {
                    assert_eq!(instance_ref.as_deref(), Some("chatgpt-maha-srv"));
                    let mut failed = self.failed_lists.lock().unwrap();
                    if *failed > 0 {
                        *failed -= 1;
                        return Some(CallToolResult::structured_error(json!({"code": "owner_read_timeout", "effect": "none"})));
                    }
                    Some(CallToolResult::structured(match cursor.as_deref() {
                        None => json!({"sessions": [row("session:other", "6b2bdc3c")], "next_cursor": "p2"}),
                        Some(_) => json!({"sessions": [row(SESSION, CHAT)], "next_cursor": null}),
                    }))
                }
                catalog::Request::Deliver(catalog::Deliver::Session { session_ref, message, request_key, settings, .. }) => {
                    self.models.lock().unwrap().push(settings.and_then(|settings| settings.model));
                    self.calls.lock().unwrap().push((session_ref, request_key, message));
                    match self.answers.lock().unwrap().pop_front().expect("a scripted answer for every deliver") {
                        Answer::Refused => Some(CallToolResult::structured_error(recorded_refusal())),
                        Answer::Unknown => Some(CallToolResult::structured_error(json!({"code": "outcome_unknown", "effect": "unknown"}))),
                        Answer::PromptRefused | Answer::PromptUnknown => unreachable!("an answer to a create"),
                        Answer::Busy => Some(CallToolResult::structured_error(json!({"code": "scope_busy", "effect": "none"}))),
                        Answer::Sent => Some(CallToolResult::structured(json!({"outcome": "confirmed",
                            "native_receipt_id": format!("ahap-receipt:v1:{}", json!({"kind": "message", "native_id": SENT_ID}))}))),
                    }
                }
                catalog::Request::Create(catalog::Create::Create { instance_ref, prompt, request_key, model, .. }) => {
                    self.models.lock().unwrap().push(model);
                    self.created.lock().unwrap().push((instance_ref, request_key, prompt));
                    match self.creates.lock().unwrap().pop_front().expect("a scripted answer for every create") {
                        // The live answer of 25.12 02:13: the runner was restarted under the queued create.
                        Answer::Refused => Some(CallToolResult::structured_error(json!({"code": "create_not_sent",
                            "create": {"effect": "none"}, "prompt": {"effect": "none"}, "reason": "AHAP request not sent"}))),
                        Answer::Sent => Some(CallToolResult::structured(json!({"callback": {"state": "disabled"},
                            "create": {"effect": "confirmed", "session_ref": "session:new"}, "prompt": {"outcome": "confirmed"}}))),
                        // The bodies of `create_task/authority.rs` for a chat whose first message is not confirmed.
                        Answer::PromptRefused => Some(CallToolResult::structured_error(json!({"create": {"effect": "confirmed", "session_ref": "session:new"},
                            "prompt": {"code": "adapter_refused", "reason": "chatgpt_click_refused", "effect": "none", "retry": "forbidden"}}))),
                        Answer::PromptUnknown => Some(CallToolResult::structured_error(json!({"create": {"effect": "confirmed", "session_ref": "session:new"},
                            "prompt": {"code": "outcome_unknown", "effect": "unknown", "retry": "forbidden"}}))),
                        _ => Some(CallToolResult::structured_error(json!({"code": "outcome_unknown", "effect": "unknown"}))),
                    }
                }
                catalog::Request::Session(catalog::Session::Messages { session_ref, .. }) => {
                    self.opened.lock().unwrap().push(session_ref);
                    None
                }
                _ => None,
            }
        })
    }
}

struct NoCompletion;

impl WorkflowCompletionReader for NoCompletion {
    fn completion(&self, _: &str, _: Option<&str>) -> Result<Option<crate::workflows::question_parse::WorkflowCompletion>, String> {
        Ok(None)
    }
}

/// The sender that wakes a Claude session: (session, text, input id) of every attempt.
#[derive(Default)]
pub(super) struct Claude(pub(super) Mutex<Vec<(String, String, String)>>);

impl WorkflowCallback for Claude {
    fn send(&self, session_id: &str, text: &str, input_id: &str) -> Result<Value, String> {
        self.0.lock().unwrap().push((session_id.to_owned(), text.to_owned(), input_id.to_owned()));
        Ok(json!({"ok": true}))
    }
}

/// The application with the recorded chat record stored, its version counted from an empty store.
pub(super) fn application(directory: &std::path::Path, owner: &Arc<Owner>) -> WorkflowApplication {
    application_owing(directory, owner, None, &Arc::default())
}

/// The same application; `owed` replaces what the recorded chat still has to send.
pub(super) fn application_owing(directory: &std::path::Path, owner: &Arc<Owner>, owed: Option<Intent>, claude: &Arc<Claude>) -> WorkflowApplication {
    let mut record: ChatRecord =
        serde_json::from_str(include_str!("../../../tests/fixtures/chatgpt-runner/pending_correction.chat_record.json")).unwrap();
    if let Some(owed) = owed {
        record.runtime.pending.clear();
        record.runtime.callbacks = vec![owed];
    }
    application_with(directory, owner, record, claude)
}

/// The application over what `directory` already stores, as after a restart of herder.
pub(super) fn reopened(directory: &std::path::Path, owner: &Arc<Owner>, claude: &Arc<Claude>) -> WorkflowApplication {
    let host = WorkflowHost {
        identity: ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("owner".into()) }), None),
        create: owner.clone(),
        create_resolver: None,
        deliver: owner.clone(),
        mcp: RelayLink::off(RelayOffReason::NoPin),
        callback: Some(claude.clone()),
        reader: Arc::new(NoCompletion),
        instance_ref: "codex-local".into(),
        cwd: directory.to_string_lossy().into_owned(),
        reads: OnceLock::new(),
    };
    let app = WorkflowApplication::open(&directory.join("owner.db")).unwrap().with_host(host);
    tick_edge::register(&app.workflows, true).unwrap();
    app
}

/// The application with one stored chat record.
fn application_with(directory: &std::path::Path, owner: &Arc<Owner>, mut record: ChatRecord, claude: &Arc<Claude>) -> WorkflowApplication {
    let app = reopened(directory, owner, claude);
    record.version = 1;
    let store = edge::WorkflowEdge { application: &app, selected: tick_edge::selected(&app.workflows).unwrap(), profile: "maha", chat: &record.chat };
    let (_, token) = store.load("maha", &record.chat).unwrap();
    assert!(store.compare_and_set(&record, token).unwrap());
    app
}

pub(super) fn account() -> Account {
    // These recorded cases predate the app default; the dedicated correction test exercises omission.
    let parsed = settings::parse(&json!({"enabled": true, "accounts": [{"profile": "maha", "account": "acct", "worker": "w", "mention": null,
        "summarizer": "session:658205bab6d4f8df9448eb1a0a302521", "leader": "session:3ad8faa4d779dcaaec0f19e9c892814d"}]}));
    parsed.accounts.into_iter().next().expect("a browser account")
}

/// One minute of the chat: no tab was read this minute, so only the record says what is owed.
fn minute(app: &WorkflowApplication, minute: u64) -> Vec<String> {
    minute_reading(app, minute, &Ok(None))
}

/// One minute of the chat with what its page answered.
fn minute_reading(app: &WorkflowApplication, minute: u64, reading: &Result<Option<ConversationSnapshot>, PassiveError>) -> Vec<String> {
    let definition = tick_edge::selected(&app.workflows).unwrap();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(tick_edge::settle(app, &definition, &account(), CHAT, reading, &[], T0 + minute * 60_000, None))
        .unwrap()
        .1
}

pub(super) fn record(app: &WorkflowApplication) -> ChatRecord {
    edge::load_chat(&app.workflows, tick_edge::WORKFLOW, "maha", CHAT, None).unwrap().0
}

#[test]
fn a_correction_refused_before_the_send_is_sent_again_under_a_new_key_until_the_chat_takes_it() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new([Answer::Refused, Answer::Refused, Answer::Sent].into()), ..Owner::default() });
    let app = application(directory.path(), &owner);
    let first = minute(&app, 1);
    assert!(first.iter().any(|line| line.contains(CHAT) && line.contains("chatgpt_draft_present")), "the refusal is named: {first:?}");
    minute(&app, 2);
    minute(&app, 3);
    // The message is in the chat: the next minute sends nothing.
    minute(&app, 4);

    let calls = owner.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 3, "{calls:?}");
    assert!(calls.iter().all(|(session, _, text)| session == SESSION && text.contains("Выполни только шаг 2")), "{calls:?}");
    let keys: std::collections::BTreeSet<&String> = calls.iter().map(|(_, key, _)| key).collect();
    assert_eq!(keys.len(), 3, "a refused key is never used again: {keys:?}");
    let after = record(&app);
    let correction = after.runtime.pending.iter().find(|intent| matches!(intent.effect, Effect::SendCorrection { .. })).unwrap();
    assert_eq!(correction.receipt.as_deref(), Some(SENT_ID), "the receipt is the id of the message in the chat");
    assert!(after.runtime.own_ids.contains(SENT_ID), "the correction is not taken for the owner's words");
}

#[test]
fn a_correction_with_an_unknown_outcome_is_only_asked_about_under_its_own_key() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new([Answer::Unknown, Answer::Busy, Answer::Sent].into()), ..Owner::default() });
    let app = application(directory.path(), &owner);
    minute(&app, 1);
    // The message may be in the chat: neither a failed lookup nor a busy owner says that it is not.
    *owner.failed_lists.lock().unwrap() = 1;
    assert!(minute(&app, 2).iter().any(|line| line.contains("owner_read_timeout")));
    for step in 3..=5 {
        minute(&app, step);
    }
    let calls = owner.calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 3);
    assert!(calls.iter().all(|(_, key, _)| *key == calls[0].1), "{calls:?}");
}

/// Live 26.12: the model was taken out of the settings while a correction waited for its confirmation. Every repeat was
/// then another request under the same key (`idempotency_conflict`), the delivery stayed unconfirmed, and the run
/// stopped with "progress timed out" although the final answer had come. A key keeps its model; a refused send, which
/// gets a new key, takes the model of the settings.
#[test]
fn a_repeated_correction_keeps_its_model_when_the_settings_change() {
    for (first, second) in [(Answer::Unknown, Some("6.2 Sol Medium")), (Answer::Refused, None)] {
        let directory = tempfile::tempdir().unwrap();
        let owner = Arc::new(Owner { answers: Mutex::new([first, Answer::Sent].into()), ..Owner::default() });
        let app = application(directory.path(), &owner);
        let definition = tick_edge::selected(&app.workflows).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        for (step, model) in [(1, Some("6.2 Sol Medium".to_owned())), (2, None)] {
            let account = Account { model, ..account() };
            runtime.block_on(tick_edge::settle(&app, &definition, &account, CHAT, &Ok(None), &[], T0 + step * 60_000, None)).unwrap();
        }
        assert_eq!(*owner.models.lock().unwrap(), vec![Some("6.2 Sol Medium".to_owned()), second.map(str::to_owned)]);
    }
}

/// Live 24.12: the page of a working chat could not be read for one minute, the sweep said "retried on the next
/// sweep", and the run was already stopped with "turn failed".
#[test]
fn a_page_that_cannot_be_read_does_not_stop_the_run() {
    for error in [PassiveError::Transport, PassiveError::Duplicate, PassiveError::AccountChanged] {
        let directory = tempfile::tempdir().unwrap();
        let owner = Arc::new(Owner { answers: Mutex::new([Answer::Sent].into()), ..Owner::default() });
        let app = application(directory.path(), &owner);
        let unreadable = Err(error);
        minute_reading(&app, 1, &unreadable);
        minute_reading(&app, 2, &unreadable);
        let after = record(&app);
        assert!(after.active.is_some() && after.runtime.run.is_some(), "{unreadable:?}: {:?}", after.last_stop);
        assert_eq!(owner.calls.lock().unwrap().len(), 1, "{unreadable:?}: what the run owes still goes out");
        // Without progress the run ends by its own clock.
        minute_reading(&app, 60, &unreadable);
        let ended = record(&app);
        assert_eq!(ended.last_stop.map(|stop| stop.reason).as_deref(), Some("progress timed out"), "{unreadable:?}");
    }
}

/// The report of a finished run is the last step of the chain: a Claude session takes it through the callback
/// sender, any other thread through its owner, once either way.
#[test]
fn the_report_of_a_finished_chat_reaches_its_thread_once() {
    for (thread, by_claude) in [("session_01MkzU3rVb6Z9ptfERyuLxyH", true), ("session:22f30b4f6afe721dcfee8a3103981ea5", false)] {
        let directory = tempfile::tempdir().unwrap();
        let owner = Arc::new(Owner { answers: Mutex::new([Answer::Sent].into()), ..Owner::default() });
        let claude = Arc::new(Claude::default());
        let owed = Intent {
            key: "finish:run-1".into(),
            effect: Effect::CallbackFinish { run_key: "run-1".into(), thread: thread.into(), text: "ГОТОВО".into() },
            receipt: None,
            attempts: 0,
            handed: None,
        };
        let app = application_owing(directory.path(), &owner, Some(owed), &claude);
        let warnings: Vec<String> = (1..=3).flat_map(|step| minute(&app, step)).collect();
        let sent = claude.0.lock().unwrap().clone();
        let delivered = owner.calls.lock().unwrap().clone();
        let expected = if by_claude { (1, 0) } else { (0, 1) };
        assert_eq!((sent.len(), delivered.len()), expected, "{thread}: {warnings:?}");
        assert!(sent.iter().map(|(to, text, _)| (to, text)).chain(delivered.iter().map(|(to, _, text)| (to, text)))
            .all(|(to, text)| to == thread && text == "ГОТОВО"));
    }
}

/// The report of a finished run to a herder session.
fn owed_report() -> Intent {
    let effect = Effect::CallbackFinish { run_key: "run-a".into(), thread: "session:parent".into(), text: "Автопилот закончил".into() };
    Intent { key: "run-a:finish".into(), effect, receipt: None, attempts: 0, handed: None }
}

#[test]
fn a_report_refused_before_the_send_is_sent_again_under_a_new_key_until_the_parent_takes_it() {
    // A full browser refuses the parent chat for longer than the ten handouts of a callback.
    let refused = 12;
    let directory = tempfile::tempdir().unwrap();
    let answers = (0..refused).map(|_| Answer::Refused).chain([Answer::Sent]).collect();
    let owner = Arc::new(Owner { answers: Mutex::new(answers), ..Owner::default() });
    let app = application_owing(directory.path(), &owner, Some(owed_report()), &Arc::default());
    for step in 1..=refused + 3 {
        minute(&app, step);
    }
    let calls = owner.calls.lock().unwrap().clone();
    assert_eq!(calls.len() as u64, refused + 1, "one report lands, nothing follows it: {calls:?}");
    let keys: std::collections::BTreeSet<&String> = calls.iter().map(|(_, key, _)| key).collect();
    assert_eq!(keys.len(), calls.len(), "a refused key is never used again: {keys:?}");
    assert!(record(&app).runtime.callbacks.is_empty());
}

#[test]
fn a_report_with_an_unknown_outcome_keeps_its_key() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new([Answer::Unknown, Answer::Busy, Answer::Sent].into()), ..Owner::default() });
    let app = application_owing(directory.path(), &owner, Some(owed_report()), &Arc::default());
    for step in 1..=4 {
        minute(&app, step);
    }
    let calls = owner.calls.lock().unwrap().clone();
    let keys: std::collections::BTreeSet<&String> = calls.iter().map(|(_, key, _)| key).collect();
    assert_eq!((calls.len(), keys.len()), (3, 1), "{calls:?}");
}

/// The question of a run to the summarizer; its key is the one the tick gives an ask intent.
fn question(run_key: &str) -> Ask {
    Ask { key: format!("{run_key}:1:0"), session: "session:summarizer".into(), role: Role::Summarizer, prompt: "Извлеки цель".into() }
}

/// Production 24.12.2026: a run stopped by its time limit left its question to the summarizer open, and the
/// questions of every later chat waited behind it.
#[tokio::test(flavor = "multi_thread")]
async fn the_open_question_of_a_stopped_run_does_not_hold_the_role_chat() {
    let directory = tempfile::tempdir().unwrap();
    let app = application(directory.path(), &Arc::new(Owner { answers: Mutex::new([Answer::Sent, Answer::Sent].into()), ..Owner::default() }));
    let start = |key: &str| {
        let args = json!({"profile": "maha", "chat": key, "start": {}});
        app.start_run_with_request_key(chat_run::CHAT_RUN.into(), "export default async () => { await sleep(3600000); }".into(), args, None, Some(key.into()))
            .map(|_| ())
    };
    start("run-a").unwrap();
    start("run-b").unwrap();
    production_ask::admit_ask(&app, &question("run-a")).unwrap();
    assert_eq!(production_ask::admit_ask(&app, &question("run-b")), Err(ask_run::BEHIND.into()), "a live run keeps its turn");

    production_edges::stop_admitted_run(&app, chat_run::CHAT_RUN, "run-a", "progress timed out").unwrap();
    let views = production_ask::run_views(&app).unwrap();
    let left = ask_run::latest_attempt(&views, &question("run-a").key).unwrap();
    assert_eq!(left.phase, ask_run::Phase::Open, "the question itself is still waiting for its answer");
    assert_eq!(production_ask::admit_ask(&app, &question("run-b")), Ok(()));
}

/// The sweep names the reason every minute the question of a chat waits, not only on the minute it was asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_question_that_waits_for_the_role_chat_is_named_by_the_sweep() {
    let directory = tempfile::tempdir().unwrap();
    let app = application(directory.path(), &Arc::new(Owner { answers: Mutex::new([Answer::Sent].into()), ..Owner::default() }));
    production_ask::admit_ask(&app, &question("run-a")).unwrap();
    let store = edge::WorkflowEdge { application: &app, selected: tick_edge::selected(&app.workflows).unwrap(), profile: "maha", chat: CHAT };
    let (mut waiting, token) = store.load("maha", CHAT).unwrap();
    let asked = question("run-b");
    waiting.version += 1;
    waiting.runtime.pending = vec![Intent {
        key: asked.key,
        effect: Effect::AskSummarizer { session: asked.session, result_id: "r".into(), prompt: asked.prompt },
        receipt: None,
        attempts: 0,
        handed: None,
    }];
    assert!(store.compare_and_set(&waiting, token).unwrap());
    let unread: Result<Option<ConversationSnapshot>, PassiveError> = Ok(None);
    let definition = tick_edge::selected(&app.workflows).unwrap();
    let (_, warnings) = tick_edge::settle(&app, &definition, &account(), CHAT, &unread, &[], T0, None).await.unwrap();
    assert!(warnings.iter().any(|line| line.contains(CHAT) && line.contains(ask_run::BEHIND)), "{warnings:?}");
}

/// Owner 24.12: «продолжай» goes out through the app of the account («продолжай через @gptadmin»). Its name is a
/// runtime setting, since users can name the app differently. Null disables it.
/// Live 26.12: a task begun above Instant was to go on at Instant, since a correction named no model. The account's
/// `model` goes with every correction, a repeated one too.
#[test]
fn a_correction_names_the_app_and_the_model_of_the_account_settings() {
    for (mention, model, start) in [
        (Some(json!("gptadmin")), Some("6.2 Sol Medium"), "Продолжай через @gptadmin.\n\n"),
        (Some(json!("@GPTAdmin")), Some("6.2 Sol High"), "Продолжай через @GPTAdmin.\n\n"),
        (None, None, "Продолжай через @GPT Admin.\n\n"),
        (Some(Value::Null), None, ""),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let owner = Arc::new(Owner { answers: Mutex::new([Answer::Refused, Answer::Sent].into()), ..Owner::default() });
        let app = application(directory.path(), &owner);
        // The recorded run one step earlier: the leader has just answered «continue».
        let store = edge::WorkflowEdge { application: &app, selected: tick_edge::selected(&app.workflows).unwrap(), profile: "maha", chat: CHAT };
        let (mut asked, token) = store.load("maha", CHAT).unwrap();
        let start_of_run = asked.active.as_ref().unwrap().start.clone();
        let answer = start_of_run.previous_answer.clone().unwrap();
        let run = asked.runtime.run.as_mut().unwrap();
        run.state.corrections.clear();
        run.state.phase = Phase::Reviewing { result_id: answer.id.clone() };
        let leader = run.reservation.leader.clone();
        asked.version += 1;
        asked.runtime.pending = vec![Intent {
            key: "ask-1".into(),
            effect: Effect::AskLeader { session: leader, result_id: answer.id.clone(), prompt: "p".into() },
            receipt: Some(json!({"verdict": "continue", "next_prompt": "Выполни шаг 2", "reason": null}).to_string()),
            attempts: 0,
            handed: None,
        }];
        assert!(store.compare_and_set(&asked, token).unwrap());

        let mut account = json!({"profile": "maha", "account": "acct", "worker": "w", "model": model,
            "summarizer": "session:658205bab6d4f8df9448eb1a0a302521", "leader": "session:3ad8faa4d779dcaaec0f19e9c892814d"});
        if let Some(mention) = &mention {
            account["mention"] = mention.clone();
        }
        let section = json!({"enabled": true, "accounts": [account]});
        let parsed = settings::parse(&section);
        assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
        let messages = start_of_run.preceding.iter().cloned().chain([answer]).collect();
        let page = Ok(Some(ConversationSnapshot { messages, omitted: Some(false), contiguous_tail_start: None }));
        let definition = tick_edge::selected(&app.workflows).unwrap();
        // The refused text is sent again as it was: the mention is added once.
        for step in 1..=2 {
            tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
                .block_on(tick_edge::settle(&app, &definition, &parsed.accounts[0], CHAT, &page, &[], T0 + step * 60_000, None))
                .unwrap();
        }
        let sent: Vec<String> = owner.calls.lock().unwrap().iter().map(|(_, _, text)| text.clone()).collect();
        let expected = format!("{start}{}", prompts::correction_text_with_task(true, "Выполни шаг 2", start_of_run.task().as_deref()));
        assert_eq!(sent, vec![expected.clone(), expected], "{mention:?}");
        assert_eq!(*owner.models.lock().unwrap(), vec![Some(model.unwrap_or("6.2 Sol Instant").to_owned()); 2], "{mention:?}");
        // The leader's list of sent corrections keeps its own words.
        assert_eq!(record(&app).runtime.run.unwrap().state.corrections[0].text, "Выполни шаг 2");
    }
}

/// The browser of 24.12.2026 15:49: its window was closed with every chat in it, and it lists what is open now.
struct NoChatTabs;

impl crate::application::browser_chat_parent::BrowserMcp for NoChatTabs {
    fn call(&self, tool: &str, _: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
        assert_eq!(tool, "browser_tabs", "nothing but the listing is asked of a browser without chat tabs");
        Ok(json!({"tabs": [{"tabId": 1, "url": "https://chatgpt.com/"}]}))
    }
}

/// One whole minute of the account while the tab of its work chat is closed.
fn minute_without_tab(app: &WorkflowApplication, now_ms: u64) -> Vec<String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(browser_tick::run_account(app, &account(), "browser-1", Arc::new(NoChatTabs), &[], now_ms))
        .unwrap()
        .2
}

#[test]
fn a_chat_without_its_tab_still_gets_the_correction_that_is_ready() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new(VecDeque::from([Answer::Sent])), ..Owner::default() });
    let app = application(directory.path(), &owner);

    let first = minute_without_tab(&app, T0);
    let second = minute_without_tab(&app, T0 + 60_000);

    let calls = owner.calls.lock().unwrap();
    assert_eq!(calls.len(), 1, "{first:?} {second:?}");
    assert_eq!(calls[0].0, SESSION);
    assert_eq!(record(&app).runtime.pending[0].receipt.as_deref(), Some(SENT_ID), "the chat took it");
}

#[test]
fn a_run_whose_tab_stays_closed_stops_after_its_time_limit() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new(VecDeque::from([Answer::Sent])), ..Owner::default() });
    let app = application(directory.path(), &owner);
    minute(&app, 0);
    assert!(record(&app).active.is_some());

    let warnings = minute_without_tab(&app, T0 + 32 * 60_000);
    minute_without_tab(&app, T0 + 33 * 60_000);

    let after = record(&app);
    assert!(after.active.is_none(), "{warnings:?}");
    assert_eq!(after.last_stop.map(|stop| stop.reason).as_deref(), Some("progress timed out"));
}

/// Live 24.12.2026 20:16: herder closed the tab of a chat 20 seconds after its first message to make room. Its record
/// held no run yet, so the sweep, which sees only open tabs, never read it and `/autopilot` was never found.
#[test]
fn a_new_chat_that_lost_its_tab_before_its_first_read_is_opened_again() {
    for (minutes_later, expected) in [(1, vec![SESSION.to_owned()]), (61, vec![])] {
        let directory = tempfile::tempdir().unwrap();
        let owner = Arc::new(Owner::default());
        let app = application_with(directory.path(), &owner, ChatRecord::new("maha", "another-chat"), &Arc::default());
        // The sweep of its first minute lists the chat and leaves the read for a later one.
        minute(&app, 0);
        assert!(record(&app).cursor.is_none() && record(&app).active.is_none());

        let warnings = minute_without_tab(&app, T0 + minutes_later * 60_000);

        assert_eq!(*owner.opened.lock().unwrap(), expected, "{minutes_later}: {warnings:?}");
    }
}

/// Live 24.12.2026 20:50: the leader's answer was not seen for 12 minutes, and both work chats stood still all that
/// time. The question stays open; its late answer is about a result the chat has already left.
#[tokio::test(flavor = "multi_thread")]
async fn a_chat_goes_on_when_its_leader_is_silent() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new([Answer::Sent, Answer::Sent].into()), ..Owner::default() });
    let app = application(directory.path(), &owner);
    let store = edge::WorkflowEdge { application: &app, selected: tick_edge::selected(&app.workflows).unwrap(), profile: "maha", chat: CHAT };
    let (mut asked, token) = store.load("maha", CHAT).unwrap();
    let start = asked.active.as_ref().unwrap().start.clone();
    let answer = start.previous_answer.clone().unwrap();
    let run = asked.runtime.run.as_mut().unwrap();
    run.state.corrections.clear();
    run.state.phase = Phase::Reviewing { result_id: answer.id.clone() };
    run.state.last_progress_at = T0 / 1000;
    let ask = Ask { key: format!("{}:7:0", start.manual_key), session: run.reservation.leader.clone(), role: Role::Leader, prompt: "p".into() };
    asked.version += 1;
    asked.runtime.pending = vec![Intent {
        key: ask.key.clone(),
        effect: Effect::AskLeader { session: ask.session.clone(), result_id: answer.id.clone(), prompt: ask.prompt.clone() },
        receipt: None,
        attempts: 0,
        handed: None,
    }];
    assert!(store.compare_and_set(&asked, token).unwrap());
    production_ask::admit_ask(&app, &ask).unwrap();

    let messages = start.preceding.iter().cloned().chain([answer]).collect();
    let page = Ok(Some(ConversationSnapshot { messages, omitted: Some(false), contiguous_tail_start: None }));
    let definition = tick_edge::selected(&app.workflows).unwrap();
    let mut sent = Vec::new();
    for minute in 1..=5 {
        let runs = production_ask::run_views(&app).unwrap();
        tick_edge::settle(&app, &definition, &account(), CHAT, &page, &runs, T0 + minute * 60_000, None).await.unwrap();
        sent.push(owner.calls.lock().unwrap().iter().filter(|(session, ..)| session == SESSION).count());
    }

    assert_eq!(sent, [0, 0, 0, 1, 1], "the leader has four minutes, then the chat goes on once");
    let text = owner.calls.lock().unwrap().iter().find(|(session, ..)| session == SESSION).unwrap().2.clone();
    assert_eq!(text, prompts::correction_text_with_task(true, super::leader_silent::GO_ON, start.task().as_deref()));
    assert!(record(&app).active.is_some());
}

/// Production 26.12.2026: six paused chats asked every 15 seconds whether their run was still theirs. Each question went into
/// the journal of its job, up to 236 KB each, and herder rewrote them all several times a second. The tick ends the job of
/// a run itself (`StopRun`), so the job only has to be there.
#[tokio::test(flavor = "multi_thread")]
async fn the_job_of_a_working_chat_run_rests_and_the_stop_of_the_tick_ends_it() {
    let directory = tempfile::tempdir().unwrap();
    let app = Arc::new(application(directory.path(), &Arc::new(Owner::default())));
    let start = record(&app).active.unwrap().start;
    let job = app
        .start_run_with_request_key(chat_run::CHAT_RUN.into(), chat_run::CHAT_RUN_SOURCE.into(), chat_run::args("maha", CHAT, &start), None, Some(start.manual_key.clone()))
        .unwrap();
    let due = tokio::time::timeout(std::time::Duration::from_secs(60), async {
        loop {
            if let Some(due) = app.jobs.get(&job.id).unwrap().unwrap().result.and_then(|result| result["due_at"].as_u64()) { return due; }
            app.tick();
            tokio::task::yield_now().await;
        }
    }).await.expect("the job rests");
    assert!(due > job.created_at_ms + 50 * 60_000, "the next question is about an hour away");

    production_edges::stop_admitted_run(&app, chat_run::CHAT_RUN, &start.manual_key, "done").unwrap();
    let left = app.jobs.get(&job.id).unwrap().unwrap().state;
    assert!(matches!(left, JobState::Cancelled | JobState::Cancelling), "{left:?}");
}
