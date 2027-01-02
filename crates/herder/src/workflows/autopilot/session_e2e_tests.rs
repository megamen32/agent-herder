//! End-to-end of the session transport: a real `WorkflowApplication` in a private directory, the
//! production tick `session_tick::run_account`, and a fake herder port that keeps the sessions. The
//! chat's messages come from the port (shaped like the live answers in `oc.json`). The autopilot asks
//! go through the production admission; the admitted ask jobs stay queued, and the test completes each
//! one with the answer of its role session, so no workflow engine runs and every step is deterministic.
use super::{
    edge, prompts, session_tick, settings, tick_edge, tick_loop::Account,
};
use crate::adapters::chatgpt::autopilot_review::EXECUTOR_NOTE;
use crate::application::{automation_jobs::JobState, coordination::channel_store::ChannelStore};
use crate::auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal};
use crate::mcp::{catalog, transport::{ApplicationFuture, ApplicationPort}};
use crate::workflows::{RelayLink, RelayOffReason, WorkflowApplication, WorkflowHost, callbacks::{WorkflowCallback, WorkflowCompletionReader}};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, AtomicUsize, Ordering}};

#[path = "goal_e2e_tests.rs"]
mod goal;

#[path = "role_recovery_e2e_tests.rs"]
mod role_recovery;
#[path = "session_restart_e2e_tests.rs"]
mod restart;

const INSTANCE: &str = "opencode-noticeplace-local";
const WORK: &str = "session:2c0345c7dd3f313ffc34e5ebe0c09298";
const SUMMARIZER: &str = "session:summarizer";
const LEADER: &str = "session:leader";
const CALLBACK: &str = "session_d6023ff5";
const COMMAND: &str = "/autopilot\nЗадача из трёх шагов, по одному шагу за ход, после каждого шага останавливайся и пиши «ШАГ N ГОТОВ»: 1) назови три планеты; 2) назови три реки; 3) назови три горы. После третьего шага напиши «ГОТОВО». Инструменты не нужны, файлы не трогай.";
const GOAL: &str = "Назвать три планеты, три реки и три горы";
const CONTINUE: &str = r#"{"verdict":"continue","next_prompt":"продолжай","reason":null}"#;
const DONE: &str = r#"{"verdict":"done","next_prompt":null,"reason":null}"#;
/// The clock of the scenario: the baseline is taken at T0, before any session of the scenario exists.
const T0: u64 = 1_797_900_000_000;

struct Message {
    id: String,
    role: &'static str,
    text: String,
    created: u64,
    finished: bool,
    /// The provider's refusal of a turn that ended without an answer.
    failure: Option<Value>,
}

#[derive(Default)]
struct Session {
    status: String,
    last_ms: u64,
    messages: Vec<Message>,
}

/// The fake herder: sessions with their messages, deliveries deduplicated by request key, and the
/// failures a scenario asks for (one owner read timeout per call kind, one lost deliver answer).
#[derive(Default)]
struct Herder {
    clock: AtomicUsize,
    ids: AtomicUsize,
    sessions: Mutex<BTreeMap<String, Session>>,
    accepted: Mutex<BTreeMap<String, String>>,
    delivered: Mutex<Vec<(String, String, String)>>,
    replies: Mutex<VecDeque<String>>,
    fail_list: AtomicBool,
    fail_messages: AtomicBool,
    lose_deliver_answer: AtomicBool,
    /// The session a human stopped: its row says so, and no message is delivered to it.
    stopped: Mutex<Option<String>>,
    /// The request key of every deliver call, repeated ones included.
    deliver_calls: Mutex<Vec<String>>,
    /// Messages per page of a session (0: the whole history in one page).
    page_size: AtomicUsize,
    /// The owner answers its pages newest first.
    newest_first: AtomicBool,
    legacy_role_page: AtomicBool,
}

fn iso(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64).expect("a valid time").to_rfc3339()
}

fn timeout_answer() -> CallToolResult {
    CallToolResult::structured(json!({"code": "owner_read_timeout", "retry_after_ms": 20000, "effect": "none"}))
}

impl Herder {
    fn now(&self) -> u64 {
        self.clock.load(Ordering::SeqCst) as u64
    }

    fn set_clock(&self, ms: u64) {
        self.clock.store(ms as usize, Ordering::SeqCst);
    }

    fn next_id(&self, prefix: &str) -> String {
        format!("{prefix}_{}", self.ids.fetch_add(1, Ordering::SeqCst) + 1)
    }

    /// Adds one message to a session (creating the session), and moves its activity to the message time.
    fn put(&self, session: &str, role: &'static str, text: &str, created: u64, finished: bool, status: &str) -> String {
        let id = self.next_id("msg");
        let mut sessions = self.sessions.lock().unwrap();
        let entry = sessions.entry(session.to_owned()).or_default();
        entry.messages.push(Message { id: id.clone(), role, text: text.to_owned(), created, finished, failure: None });
        entry.last_ms = created;
        entry.status = status.to_owned();
        id
    }

    /// Adds a turn that ended without an answer, as the live OpenCode owner shows it (session ad7eb98e, 23.12.2026).
    fn put_failed(&self, session: &str, failure: Value, created: u64) {
        self.put(session, "assistant", "", created, true, "failed");
        self.sessions.lock().unwrap().get_mut(session).unwrap().messages.last_mut().unwrap().failure = Some(failure);
    }

    /// One page of a session, oldest first unless `newest_first`, as the live OpenCode owner answers (checked 23.12.2026): `page_size` messages per page, the
    /// cursor of the next page is `page:<offset>` (the whole history when `page_size` is 0).
    fn page(&self, session: &str, cursor: Option<&str>) -> Value {
        let sessions = self.sessions.lock().unwrap();
        let mut all: Vec<Value> = sessions
            .get(session)
            .map(|entry| entry.messages.iter().map(message_json).collect())
            .unwrap_or_default();
        if self.newest_first.load(Ordering::SeqCst) {
            all.reverse();
        }
        let size = match self.page_size.load(Ordering::SeqCst) {
            0 => all.len().max(1),
            size => size,
        };
        let offset = cursor.and_then(|cursor| cursor.strip_prefix("page:")).and_then(|offset| offset.parse::<usize>().ok()).unwrap_or(0);
        let end = offset.saturating_add(size).min(all.len());
        let next = (end < all.len()).then(|| format!("page:{end}"));
        let messages = &all[offset.min(end)..end];
        if session == SUMMARIZER && self.legacy_role_page.load(Ordering::SeqCst) {
            let limitation = crate::workflows::ask_accepted::reconcile::LATEST_LIMITATION;
            return json!({"page":{"complete":false,"next_cursor":null,"limitations":[limitation],"messages":messages}});
        }
        json!({"page": {"backwards_cursor": null, "complete": next.is_none(), "next_cursor": next, "messages": messages}, "session_ref": session})
    }

    fn answer(&self, request: catalog::Request) -> Option<CallToolResult> {
        match request {
            catalog::Request::Sessions(catalog::Sessions::List { instance_ref, .. }) => {
                if self.fail_list.swap(false, Ordering::SeqCst) {
                    return Some(timeout_answer());
                }
                assert_eq!(instance_ref.as_deref(), Some(INSTANCE), "the list asks the account's instance");
                let sessions = self.sessions.lock().unwrap();
                let rows: Vec<Value> = sessions
                    .iter()
                    .map(|(session, entry)| json!({"session_ref": session, "title": session, "status": entry.status, "lastActivity": iso(entry.last_ms),
                        "human_stop": {"held": self.stopped.lock().unwrap().as_ref() == Some(session)}}))
                    .collect();
                Some(CallToolResult::structured(json!({"complete": true, "matched": rows.len(), "next_cursor": null, "sessions": rows})))
            }
            catalog::Request::Session(catalog::Session::Status { session_ref, .. }) => {
                let sessions = self.sessions.lock().unwrap();
                let entry = sessions.get(&session_ref)?;
                Some(CallToolResult::structured(json!({"session_ref": session_ref, "status": entry.status, "complete": true})))
            }
            catalog::Request::Session(catalog::Session::Messages { session_ref, cursor, .. }) => {
                if session_ref == WORK && self.fail_messages.swap(false, Ordering::SeqCst) {
                    return Some(timeout_answer());
                }
                Some(CallToolResult::structured(self.page(&session_ref, cursor.as_deref())))
            }
            catalog::Request::Deliver(catalog::Deliver::Session { session_ref, message, request_key, .. }) => {
                self.deliver_calls.lock().unwrap().push(request_key.clone());
                if self.stopped.lock().unwrap().as_ref() == Some(&session_ref) {
                    return Some(CallToolResult::structured_error(json!({"code": "not_claimed", "effect": "none"})));
                }
                let accepted = self.accepted.lock().unwrap().get(&request_key).cloned();
                let id = match accepted {
                    Some(id) => id,
                    None => {
                        let status = "idle";
                        let id = self.put(&session_ref, "user", &message, self.now(), false, status);
                        self.accepted.lock().unwrap().insert(request_key.clone(), id.clone());
                        self.delivered.lock().unwrap().push((session_ref.clone(), request_key.clone(), message.clone()));
                        // The executor answers every accepted message with its next scripted reply.
                        if session_ref == WORK
                            && let Some(reply) = self.replies.lock().unwrap().pop_front()
                        {
                            self.put(&session_ref, "assistant", &reply, self.now() + 5, true, "idle");
                        }
                        id
                    }
                };
                if session_ref == WORK && self.lose_deliver_answer.swap(false, Ordering::SeqCst) {
                    // The message was accepted, the answer was lost: the caller gets no answer at all.
                    return None;
                }
                Some(CallToolResult::structured(json!({"native_receipt_id": id})))
            }
            _ => None,
        }
    }
}

fn message_json(message: &Message) -> Value {
    let assistant = message.role == "assistant";
    if let Some(failure) = &message.failure {
        return json!({
            "completed": (message.created + 100) as f64, "created": message.created as f64, "id": message.id,
            "parent_id": null, "partial": false, "role": "assistant", "terminal_failure": failure, "text": "",
        });
    }
    json!({
        "completed": if assistant && message.finished { json!((message.created + 100) as f64) } else { Value::Null },
        "created": message.created as f64,
        "id": message.id,
        "parent_id": null,
        "partial": if assistant { json!(!message.finished) } else { Value::Null },
        "phase": if assistant { json!("stop") } else { Value::Null },
        "role": message.role,
        "text": message.text,
    })
}

impl ApplicationPort for Herder {
    fn call<'a>(&'a self, _identity: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move { self.answer(request) })
    }
}

/// The callback sender of the host: every attempt is recorded; the first attempt fails when asked to.
#[derive(Default)]
struct Callbacks {
    attempts: Mutex<Vec<(String, String, String)>>,
    fail_first: AtomicBool,
}

impl WorkflowCallback for Callbacks {
    fn send(&self, session_id: &str, text: &str, input_id: &str) -> Result<Value, String> {
        self.attempts.lock().unwrap().push((session_id.to_owned(), text.to_owned(), input_id.to_owned()));
        if self.fail_first.swap(false, Ordering::SeqCst) {
            return Err("the Claude thread is unavailable".into());
        }
        Ok(json!({"ok": true}))
    }
}

struct NoCompletion;

impl WorkflowCompletionReader for NoCompletion {
    fn completion(&self, _: &str, _: Option<&str>) -> Result<Option<crate::workflows::question_parse::WorkflowCompletion>, String> {
        Ok(None)
    }
}

fn identity() -> ConnectionIdentity {
    ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("owner".into()) }), None)
}

/// The scenario's application: a real workflow store and job registry in `directory`, the fake herder as
/// the host's ports, and the autopilot discovery registered as the owner's start does.
fn application(directory: &std::path::Path, herder: &Arc<Herder>, callbacks: &Arc<Callbacks>) -> WorkflowApplication {
    let host = WorkflowHost {
        identity: identity(),
        create: herder.clone(),
        create_resolver: None,
        deliver: herder.clone(),
        mcp: RelayLink::off(RelayOffReason::NoPin),
        callback: Some(callbacks.clone()),
        reader: Arc::new(NoCompletion),
        instance_ref: INSTANCE.into(),
        cwd: directory.to_string_lossy().into_owned(),
        reads: OnceLock::new(),
    };
    let application = WorkflowApplication::open(&directory.join("owner.db")).unwrap().with_host(host);
    tick_edge::register(&application.workflows, true).unwrap();
    application
}

fn account() -> Account {
    let parsed = settings::parse(&json!({"enabled": true, "accounts": [
        {"profile": "oc", "instance": INSTANCE, "summarizer": SUMMARIZER, "leader": LEADER, "callback": CALLBACK}
    ]}));
    assert!(parsed.warnings.is_empty(), "{:?}", parsed.warnings);
    parsed.accounts.into_iter().next().unwrap()
}

/// One minute tick of the session transport: the production `run_account` with the fake port.
fn tick(application: &WorkflowApplication, herder: &Arc<Herder>, now: u64) -> (usize, Vec<String>) {
    tick_with(application, herder, None, now)
}

fn tick_with(application: &WorkflowApplication, herder: &Arc<Herder>, channels: Option<&ChannelStore>, now: u64) -> (usize, Vec<String>) {
    herder.set_clock(now);
    let definition = tick_edge::selected(&application.workflows).unwrap();
    let port: Arc<dyn ApplicationPort> = herder.clone();
    let (identity, account) = (identity(), account());
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    runtime.block_on(session_tick::run_account(application, port, &identity, &definition, &account, channels, now)).unwrap()
}

/// Completes every open autopilot ask with the next answer of its role, and records the prompt it was given.
/// The admitted ask runs stay as the production admission left them (the test harness never runs them);
/// the answer is what the role session would have said, so the chain is the production one.
fn answer_asks(application: &WorkflowApplication, summarizer: &mut VecDeque<String>, leader: &mut VecDeque<String>, prompts: &mut Vec<(String, String)>) {
    let jobs = application.jobs.list().unwrap();
    for job in jobs.iter().filter(|job| job.kind == "workflow" && job.request_key.starts_with("autopilot-ask") && !job.state.terminal()) {
        let args = job.metadata.as_ref().map(|metadata| metadata["args"].clone()).unwrap_or(Value::Null);
        let Some(session) = args["session"].as_str() else { continue };
        let script = match session {
            SUMMARIZER => &mut *summarizer,
            LEADER => &mut *leader,
            _ => continue,
        };
        let answer = script.pop_front().expect("a scripted answer for every ask");
        prompts.push((session.to_owned(), args["prompt"].as_str().unwrap_or_default().to_owned()));
        application
            .jobs
            .update(&job.id, |record| {
                record.state = JobState::Completed;
                record.result = Some(json!(answer));
            })
            .unwrap();
    }
}

fn ask_count(application: &WorkflowApplication) -> usize {
    application.jobs.list().unwrap().iter().filter(|job| job.kind == "workflow" && job.request_key.starts_with("autopilot-ask")).count()
}

/// Seeds the sessions that existed before the autopilot was enabled, including a command that ran,
/// one that failed and one still running. All of them end before T0.
fn seed_old_sessions(herder: &Herder) {
    herder.put("session:old-command", "user", COMMAND, T0 - 9_000, false, "idle");
    herder.put("session:old-command", "assistant", "ШАГ 1 ГОТОВ", T0 - 8_000, true, "idle");
    herder.put("session:old-running", "user", COMMAND, T0 - 7_000, false, "running");
    herder.put("session:old-running", "assistant", "работаю", T0 - 6_500, false, "running");
    herder.put("session:old-failed", "user", COMMAND, T0 - 6_000, false, "failed");
    for index in 0..7 {
        herder.put(&format!("session:old-plain-{index}"), "user", "привет", T0 - 5_000 - index, false, "idle");
    }
}

#[test]
fn session_e2e_old_sessions_are_never_picked_up() {
    let directory = tempfile::tempdir().unwrap();
    let herder = Arc::new(Herder::default());
    let callbacks = Arc::new(Callbacks::default());
    let application = application(directory.path(), &herder, &callbacks);
    // The old sessions are there before the autopilot is switched on; the first tick takes the baseline.
    seed_old_sessions(&herder);
    let (chats, warnings) = tick(&application, &herder, T0);
    assert_eq!((chats, warnings.len()), (0, 0), "{warnings:?}");

    for step in 1..=5 {
        tick(&application, &herder, T0 + step * 1_000);
    }
    assert!(herder.delivered.lock().unwrap().is_empty(), "no old session is delivered to");
    assert_eq!(ask_count(&application), 0, "no old session starts an ask");

    // A new plain message in an old session is read, but it is not a command.
    herder.put("session:old-plain-0", "user", "обычное сообщение", T0 + 6_000, false, "idle");
    tick(&application, &herder, T0 + 7_000);
    assert!(herder.delivered.lock().unwrap().is_empty());
    assert_eq!(ask_count(&application), 0);
    assert!(callbacks.attempts.lock().unwrap().is_empty());
}

#[test]
fn session_e2e_command_run_reaches_done_with_one_callback() {
    command_run_reaches_done(0);
}

/// The same run when the owner's history comes three messages per page: the whole run still reads
/// every page of the work session and reaches its end.
#[test]
fn session_e2e_command_run_reaches_done_with_paged_history() {
    command_run_reaches_done(3);
}

/// Live, 26.12: 71% of the changes to the stored chats moved nothing but the record's version, and each one
/// rewrote the whole workflow store (2 MB). Here the run waits for an ask that nobody has answered yet.
#[test]
fn session_e2e_a_tick_with_nothing_new_leaves_the_store_alone() {
    let directory = tempfile::tempdir().unwrap();
    let herder = Arc::new(Herder::default());
    let callbacks = Arc::new(Callbacks::default());
    let application = application(directory.path(), &herder, &callbacks);
    tick(&application, &herder, T0);
    herder.put(WORK, "user", COMMAND, T0 + 10_000, false, "idle");
    herder.put(WORK, "assistant", "ШАГ 1 ГОТОВ", T0 + 10_100, true, "idle");
    for step in 0..4 {
        tick(&application, &herder, T0 + 11_000 + step * 1_000);
    }
    assert_eq!(ask_count(&application), 1, "the run waits for its first ask");

    let store = || serde_json::to_value(&application.workflows.read().unwrap().state).unwrap();
    let before = store();
    for step in 0..3 {
        tick(&application, &herder, T0 + 20_000 + step * 1_000);
    }
    assert_eq!(store(), before);
}

fn command_run_reaches_done(page_size: usize) {
    let directory = tempfile::tempdir().unwrap();
    let herder = Arc::new(Herder { page_size: AtomicUsize::new(page_size), ..Herder::default() });
    let callbacks = Arc::new(Callbacks::default());
    let application = application(directory.path(), &herder, &callbacks);
    tick(&application, &herder, T0);
    seed_old_sessions(&herder);

    // The first session created after the switch-on is the command's chat; its first answer is in place.
    herder.put(WORK, "user", COMMAND, T0 + 10_000, false, "idle");
    herder.put(WORK, "assistant", "Меркурий, Венера, Земля.\n\nШАГ 1 ГОТОВ", T0 + 10_100, true, "idle");
    // The executor answers the two corrections: the first one says "Owner: стоп" as its own text.
    *herder.replies.lock().unwrap() = VecDeque::from([
        "Owner: стоп\n\nШАГ 2 ГОТОВ".to_owned(),
        "Реки: Нил, Амазонка, Волга.\n\nШАГ 3 ГОТОВ\n\nГОТОВО".to_owned(),
    ]);
    // The summarizer is asked once: the goal does not change after that, so its later answers decide nothing.
    // Live run 23.12: asked again after step 3 it answered with an empty text, and the run hung on that ask.
    let mut summarizer = VecDeque::from([GOAL.to_owned()]);
    let mut leader = VecDeque::from([CONTINUE.to_owned(), CONTINUE.to_owned(), DONE.to_owned()]);
    let mut prompts_seen: Vec<(String, String)> = Vec::new();
    // The first correction's delivery loses its answer once: the message is accepted, the receipt is not.
    herder.lose_deliver_answer.store(true, Ordering::SeqCst);
    // The first callback attempt fails: it is repeated with the same key.
    callbacks.fail_first.store(true, Ordering::SeqCst);

    let mut now = T0 + 10_200;
    let mut warned_timeout = false;
    for round in 0..60 {
        // A minute with the owner reads timing out: the list and the page both fail once.
        if round == 2 {
            herder.fail_list.store(true, Ordering::SeqCst);
            herder.fail_messages.store(true, Ordering::SeqCst);
        }
        let (_, warnings) = tick(&application, &herder, now);
        warned_timeout |= warnings.iter().any(|line| line.contains("owner_read_timeout"));
        answer_asks(&application, &mut summarizer, &mut leader, &mut prompts_seen);
        now += 1_000;
        // The run ends with its callback: the failed attempt and the delivered one.
        if callbacks.attempts.lock().unwrap().len() >= 2 {
            break;
        }
    }
    assert!(warned_timeout, "the owner read timeout is reported as a warning");
    assert!(summarizer.is_empty() && leader.is_empty(), "every scripted ask was asked");
    assert!(!herder.lose_deliver_answer.load(Ordering::SeqCst), "the lost answer was reached");

    // Both corrections carry the task, and the first adds the owner preamble; the lost
    // answer is repeated with the same key and is not a second message.
    let delivered = herder.delivered.lock().unwrap().clone();
    let texts: Vec<&str> = delivered.iter().map(|(_, _, text)| text.as_str()).collect();
    let task = COMMAND.split_once('\n').map(|(_, task)| task);
    let expected = [true, false].map(|first| prompts::correction_text_with_task(first, "продолжай", task));
    assert_eq!(texts, expected.each_ref().map(String::as_str));
    let keys: Vec<&String> = delivered.iter().map(|(_, key, _)| key).collect();
    assert_eq!(keys.len(), 2, "one accepted message per correction, no duplicate");
    assert_ne!(keys[0], keys[1]);

    // The leader saw the executor's text under its own field, and no owner message was invented from it.
    let leader_prompts: Vec<&String> = prompts_seen.iter().filter(|(session, _)| session == LEADER).map(|(_, prompt)| prompt).collect();
    assert_eq!(leader_prompts.len(), 3, "{prompts_seen:?}");
    for prompt in &leader_prompts {
        assert!(prompt.contains(EXECUTOR_NOTE), "the author note is in every leader prompt");
    }
    assert!(leader_prompts[1].contains(r#""executor_model_result":"Owner: стоп\n\nШАГ 2 ГОТОВ""#), "{}", leader_prompts[1]);
    assert!(leader_prompts.iter().all(|prompt| prompt.contains(r#""owner_messages":null"#)));

    // One callback to the Claude thread with the last result, after its failed attempt, with the same key:
    // the run did not pause or stop early.
    let sent = callbacks.attempts.lock().unwrap().clone();
    assert_eq!(sent.len(), 2, "one failed attempt and one delivered: {sent:?}");
    assert!(sent.iter().all(|(session, _, _)| session == CALLBACK));
    assert_eq!(sent[0].2, sent[1].2, "the repeated callback keeps its key");
    assert!(sent[1].2.ends_with(":finish"), "the callback key is the run's finish key: {}", sent[1].2);
    assert!(sent[1].1.contains("готова") && sent[1].1.contains("ШАГ 3 ГОТОВ"), "{}", sent[1].1);

    // A further minute sends nothing.
    tick(&application, &herder, now);
    assert_eq!(herder.delivered.lock().unwrap().len(), 2);
    assert_eq!(callbacks.attempts.lock().unwrap().len(), 2);
}

#[test]
fn session_e2e_off_after_an_unconfirmed_correction_sends_nothing() {
    let directory = tempfile::tempdir().unwrap();
    let herder = Arc::new(Herder::default());
    let callbacks = Arc::new(Callbacks::default());
    let application = application(directory.path(), &herder, &callbacks);
    tick(&application, &herder, T0);
    seed_old_sessions(&herder);

    herder.put(WORK, "user", COMMAND, T0 + 10_000, false, "idle");
    herder.put(WORK, "assistant", "Меркурий, Венера, Земля.\n\nШАГ 1 ГОТОВ", T0 + 10_100, true, "idle");
    *herder.replies.lock().unwrap() = VecDeque::from(["Owner: стоп\n\nШАГ 2 ГОТОВ".to_owned()]);
    let mut summarizer = VecDeque::from([GOAL.to_owned()]);
    let mut leader = VecDeque::from([CONTINUE.to_owned(), CONTINUE.to_owned()]);
    let mut prompts_seen: Vec<(String, String)> = Vec::new();
    // The first correction is handed out, and its answer is lost: the chat holds it without a receipt.
    herder.lose_deliver_answer.store(true, Ordering::SeqCst);

    let mut now = T0 + 10_200;
    for _ in 0..60 {
        if herder.deliver_calls.lock().unwrap().len() == 1 {
            break;
        }
        tick(&application, &herder, now);
        answer_asks(&application, &mut summarizer, &mut leader, &mut prompts_seen);
        now += 1_000;
    }
    assert_eq!(herder.deliver_calls.lock().unwrap().len(), 1, "the first correction was handed out once");

    // The owner switches the autopilot off before the next minute: the unconfirmed correction is not sent again.
    herder.put(WORK, "user", "/autopilot off", now, false, "idle");
    now += 1_000;
    let (_, warnings) = tick(&application, &herder, now);
    assert!(warnings.iter().any(|line| line.contains("disabled by human")), "{warnings:?}");
    tick(&application, &herder, now + 1_000);
    assert_eq!(herder.deliver_calls.lock().unwrap().len(), 1, "no deliver after the off");
    assert_eq!(herder.delivered.lock().unwrap().len(), 1);
}

/// A run whose job is lost (a herder restart) is cleared by the stale-start check, and its owner gets one
/// interrupted callback from the next minute. The run is not resumed by itself.
#[test]
fn session_e2e_cancelled_run_owes_one_interrupted_callback() {
    let directory = tempfile::tempdir().unwrap();
    let herder = Arc::new(Herder::default());
    let callbacks = Arc::new(Callbacks::default());
    let application = application(directory.path(), &herder, &callbacks);
    tick(&application, &herder, T0);
    seed_old_sessions(&herder);

    herder.put(WORK, "user", COMMAND, T0 + 10_000, false, "idle");
    herder.put(WORK, "assistant", "Меркурий, Венера, Земля.\n\nШАГ 1 ГОТОВ", T0 + 10_100, true, "idle");
    // The minute ticks admit the command; the stored start names the job of its run.
    let mut now = T0 + 10_200;
    let mut run_id = None;
    for _ in 0..5 {
        tick(&application, &herder, now);
        now += 1_000;
        run_id = edge::load_chat(&application.workflows, tick_edge::WORKFLOW, "oc", WORK, None)
            .unwrap()
            .0
            .active
            .and_then(|active| active.run_id);
        if run_id.is_some() {
            break;
        }
    }
    let run_id = run_id.expect("the command run is admitted");
    // The job ends cancelled outside the tick: nothing else writes the chat record.
    application.jobs.update(&run_id, |job| job.state = JobState::Cancelled).unwrap();

    assert_eq!(tick_edge::clear_stale_active(&application, "oc", now).unwrap(), vec![WORK.to_owned()]);
    tick(&application, &herder, now + 1_000);
    let sent = callbacks.attempts.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "exactly one callback: {sent:?}");
    assert_eq!(sent[0].0, CALLBACK);
    assert!(sent[0].2.ends_with(":finish"), "the callback key is the run's finish key: {}", sent[0].2);
    assert!(sent[0].1.contains("прервана") && sent[0].1.contains("/autopilot"), "{}", sent[0].1);

    // The next minute sends nothing, delivers nothing to the work chat, and does not restart the run.
    tick(&application, &herder, now + 2_000);
    assert_eq!(callbacks.attempts.lock().unwrap().len(), 1);
    assert!(herder.deliver_calls.lock().unwrap().is_empty());
    let (record, _) = edge::load_chat(&application.workflows, tick_edge::WORKFLOW, "oc", WORK, None).unwrap();
    assert!(record.active.is_none(), "the interrupted run is not resumed");
}
