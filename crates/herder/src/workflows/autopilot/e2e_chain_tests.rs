//! End-to-end chain in memory: `run_once` on a fake discovery store and a fake chat. The chat is a
//! list of messages; a delivered message appears in it with the id the edge reports, so the tick
//! reconciles it as the autopilot's own input. Asks are answered by a script, one answer per ask.
use super::{
    CasToken, ChatRecord, DiscoveryEdge, Start,
    ask_queue::{Ask, Role as AskRole},
    live::Edges,
    live_run::{Settled, run_once},
    manual_key,
    roles::Reservation,
    tick::{Effect, Observation, Receipt},
    tick_loop::status_of,
};
use crate::adapters::chatgpt::{NormalizedMessage, Role, autopilot_loop::delivery_key, passive::ConversationSnapshot};
use serde_json::json;
use std::{cell::{Cell, RefCell}, collections::VecDeque};

const PROFILE: &str = "maha";
const CHAT: &str = "chat-1";
const THREAD: &str = "thread-1";
const COMMAND: &str = "/autopilot сделай три шага по порядку";
const GOAL: &str = "Сделать три шага";
const CONTINUE: &str = r#"{"verdict":"continue","next_prompt":"продолжай","reason":null}"#;
const DONE: &str = r#"{"verdict":"done","next_prompt":null,"reason":null}"#;
const BLOCKED: &str = r#"{"verdict":"blocked","next_prompt":null,"reason":"нужна помощь"}"#;

fn user(id: &str, text: &str) -> NormalizedMessage {
    NormalizedMessage { question: None,
        id: id.into(),
        role: Role::User,
        text: text.into(),
        attachments: vec![],
        create_time: None,
        model: None,
        phase: None,
        completion_status: None,
        end_turn: None, tools: None, effort: None,
    }
}

fn answer(id: &str, text: &str) -> NormalizedMessage {
    NormalizedMessage {
        role: Role::Assistant,
        completion_status: Some("finished_successfully".into()),
        end_turn: Some(true), tools: None, effort: None,
        ..user(id, text)
    }
}

fn block<F: std::future::Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(future)
}

fn roles() -> Reservation {
    Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() }
}

/// Discovery store with the CAS rule of the workflow edge: the expected revision must be the stored
/// one, and the saved record is exactly one revision ahead.
struct Store {
    stored: RefCell<ChatRecord>,
}

impl DiscoveryEdge for Store {
    type Error = String;

    fn load(&self, profile: &str, chat: &str) -> Result<(ChatRecord, CasToken), String> {
        let record = self.stored.borrow().clone();
        assert_eq!((record.profile.as_str(), record.chat.as_str()), (profile, chat));
        let token = CasToken { revision: record.version, existed: true, lifetime: None };
        Ok((record, token))
    }

    fn compare_and_set(&self, record: &ChatRecord, expected: CasToken) -> Result<bool, String> {
        let mut stored = self.stored.borrow_mut();
        if expected.revision != stored.version || record.version != expected.revision + 1 {
            return Ok(false);
        }
        *stored = record.clone();
        Ok(true)
    }

    fn admit(&self, start: &Start) -> Result<String, String> {
        Ok(format!("job-{}", start.manual_key))
    }
}

/// The chat and the effects it receives. `log` names every effect in the order it was performed.
#[derive(Default)]
struct World {
    messages: RefCell<Vec<NormalizedMessage>>,
    answers: RefCell<VecDeque<String>>,
    ids: Cell<usize>,
    log: RefCell<Vec<String>>,
    callback_failures: Cell<usize>,
}

impl World {
    fn say(&self, from_user: bool, text: &str) -> String {
        self.ids.set(self.ids.get() + 1);
        let id = format!("m{}", self.ids.get());
        let message = if from_user { user(&id, text) } else { answer(&id, text) };
        self.messages.borrow_mut().push(message);
        id
    }

    fn script(&self, bodies: &[&str]) {
        *self.answers.borrow_mut() = bodies.iter().map(|body| (*body).to_owned()).collect();
    }
}

impl Edges for World {
    async fn open(&self, _: &str, _: &str, _: Option<&str>) -> Result<(), String> {
        unreachable!("no new chat in this test")
    }

    async fn enqueue(&self, ask: &Ask) -> Result<(), String> {
        let role = match ask.role {
            AskRole::Summarizer => "Summarizer",
            AskRole::Leader => "Leader",
        };
        self.log.borrow_mut().push(format!("enqueue:{role}"));
        Ok(())
    }

    async fn deliver(&self, key: &str, text: &str, _: Option<&str>) -> Result<Option<String>, String> {
        self.log.borrow_mut().push(format!("deliver:{key}:{text}"));
        Ok(Some(self.say(true, text)))
    }

    async fn notify(&self, key: &str, text: &str, _: Option<&str>) -> Result<Option<String>, String> {
        self.log.borrow_mut().push(format!("notify:{key}:{text}"));
        Ok(Some(self.say(true, text)))
    }

    async fn callback(&self, key: &str, thread: &str, text: &str) -> Result<(), String> {
        self.log.borrow_mut().push(format!("callback:{key}:{thread}:{text}"));
        if self.callback_failures.get() > 0 {
            self.callback_failures.set(self.callback_failures.get() - 1);
            return Err("callback unavailable".into());
        }
        Ok(())
    }

    async fn stop(&self, run_key: &str, reason: &str) -> Result<(), String> {
        self.log.borrow_mut().push(format!("stop:{run_key}:{reason}"));
        Ok(())
    }
}

/// The receipt of the first ask still waiting for its answer, taken from the script in order.
fn scripted_answer(record: &ChatRecord, answers: &RefCell<VecDeque<String>>) -> Option<Receipt> {
    let ask = record.runtime.pending.iter().find(|intent| {
        intent.receipt.is_none() && matches!(intent.effect, Effect::AskSummarizer { .. } | Effect::AskLeader { .. })
    })?;
    let body = answers.borrow_mut().pop_front()?;
    Some(Receipt { key: ask.key.clone(), body })
}

/// One minute tick: the chat as it is now, observed and settled by `run_once`.
fn tick(store: &Store, world: &World, now_ms: u64) -> Settled {
    let snapshot = ConversationSnapshot {
        messages: world.messages.borrow().clone(),
        omitted: Some(false),
        contiguous_tail_start: None,
    };
    let roles = roles();
    block(run_once(true, store, world, PROFILE, CHAT, now_ms, |record| Observation::View {
        snapshot: &snapshot,
        status: status_of(&snapshot.messages),
        roles: &roles,
        others: &[],
        callback: Some(THREAD),
        receipt: scripted_answer(record, &world.answers),
        entry_cursor: None, declared: None,
    }))
    .unwrap()
}

/// A chat whose first message is `/autopilot` with its task, and whose first answer is ready.
fn started_chat() -> (Store, World) {
    let mut record = ChatRecord::new(PROFILE, CHAT);
    record.cursor = Some(String::new());
    let store = Store { stored: RefCell::new(record) };
    let world = World::default();
    world.messages.borrow_mut().push(user("cmd", COMMAND));
    world.messages.borrow_mut().push(answer("r1", "ШАГ 1 ГОТОВ"));
    (store, world)
}

fn run_key() -> String {
    manual_key(PROFILE, CHAT, "cmd")
}

/// Leader continues twice, then reports done. Ticks run at one-second steps, the chat answers in between.
fn drive_to_done(store: &Store, world: &World) {
    tick(store, world, 1_000);
    tick(store, world, 2_000);
    tick(store, world, 3_000);
    world.say(false, "ШАГ 2 ГОТОВ");
    tick(store, world, 4_000);
    tick(store, world, 5_000);
    tick(store, world, 6_000);
    world.say(false, "ШАГ 3 ГОТОВ. ГОТОВО");
    tick(store, world, 7_000);
    tick(store, world, 8_000);
    tick(store, world, 9_000);
}

#[test]
fn correction_delivery_keeps_the_owner_task_inside_the_wire_limit() {
    let task = format!("{}\nDo not run cargo here.", "x".repeat(22_970));
    let suggestion = "Проверь результаты CI. ".repeat(200);
    let response = json!({"verdict":"continue","next_prompt":suggestion,"reason":null}).to_string();
    let (store, world) = started_chat();
    world.messages.borrow_mut()[0].text = format!("/autopilot {task}");
    world.script(&[GOAL, &response]);
    for now in [1_000, 2_000, 3_000, 4_000] { tick(&store, &world, now); }
    let log = world.log.borrow();
    let delivery: Vec<_> = log.iter().filter(|line| line.starts_with("deliver:")).collect();
    assert_eq!(delivery.len(), 1);
    let messages = world.messages.borrow();
    let sent = &messages.last().unwrap().text;
    assert!(sent.encode_utf16().count() <= crate::domain::attachment::BROWSER_MESSAGE_UNITS,
        "message has {} UTF-16 units", sent.encode_utf16().count());
    assert!(sent.contains(&task), "the owner task must remain verbatim");
    assert!(sent.contains("сокращено"), "the partial suggestion must be named");
}

#[test]
fn an_owner_task_alone_over_the_wire_limit_is_not_delivered() {
    let task = "x".repeat(crate::domain::attachment::BROWSER_MESSAGE_UNITS + 1);
    let (store, world) = started_chat();
    world.messages.borrow_mut()[0].text = format!("/autopilot {task}");
    world.script(&[GOAL, CONTINUE]);
    for now in [1_000, 2_000, 3_000, 4_000] { tick(&store, &world, now); }
    let log = world.log.borrow();
    assert!(!log.iter().any(|line| line.starts_with("deliver:")));
    assert!(log.iter().any(|line| line.starts_with("stop:") && line.contains("не отправлена")));
    assert!(store.stored.borrow().active.is_none());
}

#[test]
fn autopilot_chain_from_leader_answer_to_done_is_reported_once() {
    let (store, world) = started_chat();
    world.script(&[GOAL, CONTINUE, CONTINUE, DONE]);
    let key = run_key();

    tick(&store, &world, 1_000);
    assert_eq!(world.log.borrow().as_slice(), ["enqueue:Summarizer"]);
    tick(&store, &world, 2_000);
    assert_eq!(world.log.borrow().as_slice(), ["enqueue:Summarizer", "enqueue:Leader"]);
    drive_to_done(&store, &world);

    let log = world.log.borrow().clone();
    // The goal is asked once; every later result goes straight to the leader.
    let asks: Vec<&str> = log.iter().map(String::as_str).filter(|line| line.starts_with("enqueue:")).collect();
    assert_eq!(asks, ["enqueue:Summarizer", "enqueue:Leader", "enqueue:Leader", "enqueue:Leader"]);
    let deliveries: Vec<&String> = log.iter().filter(|line| line.starts_with("deliver:")).collect();
    assert_eq!(deliveries.len(), 2, "log: {log:?}");
    // The first correction carries the owner preamble; both carry the task.
    let task = COMMAND.strip_prefix("/autopilot ");
    let preamble = super::prompts::correction_text_with_task(true, "продолжай", task);
    let next = super::prompts::correction_text_with_task(false, "продолжай", task);
    assert_eq!(deliveries[0], &format!("deliver:{}:{preamble}", delivery_key(&key, "r1")));
    assert_eq!(deliveries[1], &format!("deliver:{}:{next}", delivery_key(&key, "m2")));
    assert_eq!(
        log.iter().filter(|line| line.starts_with("stop:")).collect::<Vec<_>>(),
        [&format!("stop:{key}:done")],
    );
    let callbacks: Vec<&String> = log.iter().filter(|line| line.starts_with("callback:")).collect();
    assert_eq!(callbacks.len(), 1, "log: {log:?}");
    assert_eq!(
        callbacks[0],
        &format!(
            "callback:{key}:finish:{THREAD}:Автопилот: задача готова\n\nШАГ 3 ГОТОВ. ГОТОВО\n\nЧат: {CHAT}",
        ),
    );

    let stored = store.stored.borrow();
    assert!(stored.active.is_none() && stored.roles.is_none(), "roles are released after the stop");
    assert!(stored.runtime.pending.is_empty() && stored.runtime.callbacks.is_empty());
    drop(stored);

    // A tick after the end sends nothing.
    let before = world.log.borrow().len();
    tick(&store, &world, 10_000);
    assert_eq!(world.log.borrow().len(), before);
}

#[test]
fn autopilot_chain_blocked_leader_pauses_once_and_a_human_reply_resumes() {
    let (store, world) = started_chat();
    world.script(&[GOAL, BLOCKED]);
    let key = run_key();

    tick(&store, &world, 1_000);
    tick(&store, &world, 2_000);
    tick(&store, &world, 3_000);
    let notice = "Автопилот на паузе: нужна помощь";
    let log = world.log.borrow().clone();
    assert_eq!(log.iter().filter(|line| line.starts_with("notify:")).count(), 1, "log: {log:?}");
    assert_eq!(log.iter().filter(|line| line.starts_with("callback:")).count(), 1, "log: {log:?}");
    assert!(log.iter().any(|line| line.ends_with(&format!(":{THREAD}:{notice}"))), "log: {log:?}");

    // The notice has its receipt now: a tick while paused sends nothing more.
    tick(&store, &world, 4_000);
    assert_eq!(world.log.borrow().len(), log.len());

    world.say(true, "продолжай");
    world.say(false, "ШАГ 2 ГОТОВ");
    tick(&store, &world, 5_000);
    tick(&store, &world, 6_000);
    let log = world.log.borrow().clone();
    assert_eq!(log.last().map(String::as_str), Some("enqueue:Leader"), "log: {log:?}");
    assert!(!log.iter().any(|line| line.starts_with("stop:")), "run continues: {log:?}");
    assert_eq!(log.iter().filter(|line| line.starts_with("callback:")).count(), 1);
    assert!(store.stored.borrow().active.as_ref().is_some_and(|active| active.start.manual_key == key));
}

#[test]
fn autopilot_chain_failed_callback_is_retried_with_the_same_key() {
    let (store, world) = started_chat();
    world.script(&[GOAL, CONTINUE, CONTINUE, DONE]);
    world.callback_failures.set(1);
    let key = run_key();
    drive_to_done(&store, &world);
    tick(&store, &world, 10_000);

    let callbacks: Vec<String> = world.log.borrow().iter().filter(|line| line.starts_with("callback:")).cloned().collect();
    assert_eq!(callbacks.len(), 2, "the first attempt failed, the retry is the second: {callbacks:?}");
    assert_eq!(callbacks[0], callbacks[1], "the retry carries the same key and text");
    assert!(callbacks[0].starts_with(&format!("callback:{key}:finish:{THREAD}:")));
    assert_eq!(world.log.borrow().iter().filter(|line| line.starts_with("stop:")).count(), 1);
    assert!(store.stored.borrow().runtime.callbacks.is_empty());
}

#[test]
fn autopilot_chain_owed_callback_does_not_block_the_next_run() {
    let (store, world) = started_chat();
    world.script(&[GOAL, CONTINUE, CONTINUE, DONE, GOAL]);
    world.callback_failures.set(usize::MAX);
    let first = run_key();
    drive_to_done(&store, &world);
    assert_eq!(store.stored.borrow().runtime.callbacks.len(), 1, "the callback stays owed");

    world.say(true, "/autopilot ещё раз");
    tick(&store, &world, 10_000);
    let stored = store.stored.borrow();
    let active = stored.active.as_ref().expect("the next start is claimed");
    assert_ne!(active.start.manual_key, first);
    assert_eq!(stored.runtime.callbacks.len(), 1, "the owed callback is still handed out, not cleared");
    drop(stored);
    assert_eq!(world.log.borrow().last().map(String::as_str), Some("enqueue:Summarizer"));
}

#[test]
fn autopilot_chain_carries_a_task_of_many_steps_to_done() {
    let (store, world) = started_chat();
    let steps = 20;
    let mut script = vec![GOAL];
    script.extend(vec![CONTINUE; steps - 1]);
    script.push(DONE);
    world.script(&script);
    for minute in 1..=(4 * steps as u64) {
        tick(&store, &world, minute * 60_000);
        // The executor answers each correction before the next minute.
        let delivered = world.log.borrow().iter().filter(|line| line.starts_with("deliver:")).count();
        let answered = world.messages.borrow().iter().filter(|message| message.role == Role::Assistant).count();
        if delivered == answered {
            world.say(false, &format!("ШАГ {} ГОТОВ", answered + 1));
        }
    }
    let log = world.log.borrow();
    assert_eq!(log.iter().filter(|line| line.starts_with("deliver:")).count(), steps - 1, "log: {log:?}");
    assert_eq!(log.iter().filter(|line| line.starts_with("stop:")).collect::<Vec<_>>(), [&format!("stop:{}:done", run_key())]);
    assert_eq!(log.iter().filter(|line| line.starts_with("callback:")).count(), 1);
}

/// Production 24.12.2026 21:16: the ninth question to the leader carried 8 earlier corrections and weighed 16461
/// bytes. The page took 16000 then, so nothing was sent, and the role chat was closed to every run for ten minutes.
/// The page counts UTF-16 units now; an answer with a build log is still longer.
#[test]
fn autopilot_chain_every_question_of_a_long_run_fits_one_message() {
    let (store, world) = started_chat();
    let before = [user("old", "Вопрос"), answer("old-answer", &"Длинная прошлая переписка. ".repeat(1_000))];
    world.messages.borrow_mut().splice(0..0, before);
    let goal = format!("Сделать шаги по порядку. {}", "Условие задачи. ".repeat(190));
    let correction = json!({"verdict": "continue", "next_prompt": "Покажи diff и статус проверок. ".repeat(16), "reason": null}).to_string();
    let mut bodies = vec![goal.as_str()];
    bodies.extend([correction.as_str(); 12]);
    world.script(&bodies);
    let mut asked = std::collections::BTreeMap::new();
    for second in 1..=45 {
        tick(&store, &world, second * 1_000);
        for intent in &store.stored.borrow().runtime.pending {
            if let Effect::AskSummarizer { prompt, .. } | Effect::AskLeader { prompt, .. } = &intent.effect {
                asked.insert(intent.key.clone(), prompt.clone());
            }
        }
        if world.messages.borrow().last().unwrap().role == Role::User {
            // One of the answers is a whole build log.
            let size = if asked.len() == 5 { 2_000 } else { 60 };
            world.say(false, &format!("Начало {second}. {} Итог {second}.", "Проверка идёт. ".repeat(size)));
        }
    }
    assert_eq!(asked.len(), 14, "the goal and thirteen reviews");
    let sizes: Vec<usize> = asked.values().map(|prompt| prompt.encode_utf16().count()).collect();
    assert!(sizes.iter().all(|size| *size <= crate::domain::attachment::BROWSER_MESSAGE_UNITS), "{sizes:?}");
}
