//! A chat that lost its tool goes on in a new one. Live 25.12.2026 03:00: from its third turn the executor no longer
//! saw GPT Admin, while another chat of the account did. The leader answered with a reason of 340 characters, herder
//! refused the whole answer, and the run ended with "turn failed". The production `tick_edge::settle` over a real store.
use super::{
    ChatRecord, DiscoveryEdge,
    chat_delivery_e2e_tests::{CHAT, Answer, Claude, Owner, T0, account, application_owing, record},
    edge, new_chat,
    tick::{Effect, Intent}, tick_edge,
};
use crate::adapters::chatgpt::{autopilot_loop::Phase, passive::ConversationSnapshot};
use crate::workflows::WorkflowApplication;
use serde_json::json;
use std::sync::{Arc, Mutex};

/// The leader's answer of 02:57:19, as recorded.
const RECORDED_BLOCKED: &str = r#"<escape>{"verdict":"blocked","next_prompt":null,"reason":"GPT Admin отсутствует среди доступных инструментов исполнителя два хода подряд. Обязательный доступ к server-100 невозможен, а альтернативный способ выполнения не предусмотрен целью. Владельцу или администратору необходимо восстановить доступность GPT Admin в сессии исполнителя и возобновить задачу. Последний результат: 333 теста прошли, 46 упали, TEST_EXIT=101. Шаги 2–9 не завершены."}</escape>"#;
const DONE_SO_FAR: &str = "Сделано: тесты прогнаны, 46 красных. Дальше: исправь cron_tests.rs.";

fn new_chat_verdict() -> String {
    json!({"verdict": "new_chat", "next_prompt": DONE_SO_FAR, "reason": null}).to_string()
}

/// The recorded run at the moment its leader has answered `verdict`. `hint` is the text of its `/autopilot` command.
fn reviewed(directory: &std::path::Path, owner: &Arc<Owner>, claude: &Arc<Claude>, verdict: &str, hint: Option<&str>) -> (WorkflowApplication, ConversationSnapshot) {
    let app = application_owing(directory, owner, None, claude);
    let store = edge::WorkflowEdge { application: &app, selected: tick_edge::selected(&app.workflows).unwrap(), profile: "maha", chat: CHAT };
    let (mut chat, token): (ChatRecord, _) = store.load("maha", CHAT).unwrap();
    let start = &mut chat.active.as_mut().unwrap().start;
    start.hint = hint.map(str::to_owned);
    let answer = start.previous_answer.clone().unwrap();
    let messages = start.preceding.iter().cloned().chain([answer.clone()]).collect();
    let run = chat.runtime.run.as_mut().unwrap();
    run.goal = Some("Цель: довести правку pace.rs до PR".into());
    run.callback = Some("session_01MkzU3rVb6Z9ptfERyuLxyH".into());
    run.state.corrections.clear();
    run.state.phase = Phase::Reviewing { result_id: answer.id.clone() };
    chat.runtime.pending = vec![Intent {
        key: "ask-1".into(),
        effect: Effect::AskLeader { session: run.reservation.leader.clone(), result_id: answer.id, prompt: "p".into() },
        receipt: Some(verdict.to_owned()),
        attempts: 0,
    }];
    chat.version += 1;
    assert!(store.compare_and_set(&chat, token).unwrap());
    (app, ConversationSnapshot { messages, omitted: Some(false), contiguous_tail_start: None })
}

fn minutes(app: &WorkflowApplication, page: &ConversationSnapshot, count: u64) -> Vec<String> {
    let definition = tick_edge::selected(&app.workflows).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    (1..=count)
        .flat_map(|minute| {
            let reading = Ok(Some(page.clone()));
            runtime.block_on(tick_edge::settle(app, &definition, &account(), CHAT, &reading, &[], T0 + minute * 60_000, None)).unwrap().1
        })
        .collect()
}

#[test]
fn a_long_reason_of_the_leader_pauses_the_run_and_reaches_the_thread() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new([Answer::Sent].into()), ..Owner::default() });
    let (app, page) = reviewed(directory.path(), &owner, &Arc::default(), RECORDED_BLOCKED, None);
    minutes(&app, &page, 1);
    let after = record(&app);
    assert_eq!(after.last_stop.map(|stop| stop.reason), None, "a blocked run waits for the person");
    let Phase::Paused { reason } = after.runtime.run.unwrap().state.phase else { panic!("the run is paused") };
    assert!(reason.starts_with("GPT Admin отсутствует"), "{reason}");
}

#[test]
fn a_chat_without_its_tool_goes_on_in_one_new_chat() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { creates: Mutex::new([Answer::Refused, Answer::Unknown, Answer::Sent].into()), ..Owner::default() });
    let (app, page) = reviewed(directory.path(), &owner, &Arc::default(), &new_chat_verdict(), Some("доведи правку до PR"));
    let warnings = minutes(&app, &page, 6);

    let created = owner.created.lock().unwrap().clone();
    assert_eq!(created.len(), 3, "a refused and an unknown creation are repeated, a confirmed one is not: {warnings:?}");
    assert_ne!(created[0].1, created[1].1, "a refused key is spent");
    assert_eq!(created[1].1, created[2].1, "an unknown outcome is asked about under its own key");
    let (instance, _, text) = &created[2];
    assert_eq!(instance, "chatgpt-maha-srv");
    assert!(text.starts_with("/autopilot\n") && text.contains("довести правку pace.rs до PR") && text.contains(DONE_SO_FAR), "{text}");
    assert!(owner.calls.lock().unwrap().is_empty(), "the chat without the tool gets nothing more");
    let after = record(&app);
    assert_eq!(after.last_stop.map(|stop| stop.reason).as_deref(), Some(new_chat::MOVED));
    assert!(after.active.is_none() && after.roles.is_none() && after.runtime.callbacks.is_empty());
}

#[test]
fn the_moves_of_one_task_are_limited() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new([Answer::Sent].into()), ..Owner::default() });
    let last = new_chat::first_message("цель", "шаг 2", new_chat::MAX_MOVES);
    let hint = last.strip_prefix("/autopilot\n");
    let (app, page) = reviewed(directory.path(), &owner, &Arc::default(), &new_chat_verdict(), hint);
    minutes(&app, &page, 1);
    assert!(owner.created.lock().unwrap().is_empty());
    assert!(matches!(record(&app).runtime.run.unwrap().state.phase, Phase::Paused { .. }), "the person is asked");
}

/// No new chat can be opened: the thread hears that the work stopped, with the last result.
#[test]
fn a_new_chat_that_never_opens_is_reported_to_the_thread() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { creates: Mutex::new((0..20).map(|_| Answer::Unknown).collect()), ..Owner::default() });
    let claude = Arc::new(Claude::default());
    let (app, page) = reviewed(directory.path(), &owner, &claude, &new_chat_verdict(), None);
    minutes(&app, &page, 14);
    let sent = claude.0.lock().unwrap().clone();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].1.contains(new_chat::NOT_OPENED), "{sent:?}");
    assert!(record(&app).runtime.callbacks.is_empty());
}
