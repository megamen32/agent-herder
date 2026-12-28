//! A turn without a single tool call. Live 26.12.2026 12:00-12:15, three tasks in a row: the executor saw GPT Admin, called
//! nothing and answered in two seconds; the leader wrote a long correction, then moved the task to a new chat, twice, and
//! the run asked for a person. A chat that has worked before is told once to call; a new one is given up. The production
//! `tick_edge::settle` over a real store.
use super::{
    ChatRecord, DiscoveryEdge, Start, apply_messages,
    chat_delivery_e2e_tests::{Answer, CHAT, Claude, Owner, T0, account, record},
    edge, idle_turn, new_chat, new_chat_e2e_tests::reviewed, tick::Effect, tick_edge,
};
use crate::adapters::chatgpt::{NormalizedMessage, Role, autopilot_loop::Phase, passive::ConversationSnapshot};
use std::sync::{Arc, Mutex};

/// The recorded answer of chat 6b2f83cf.
const NOTHING_DONE: &str = "Фактическое чтение `mcp_deliver/port.rs` через GPT Admin в этом ходе не выполнено. Результата вызова нет.";

fn row(id: &str, role: Role, tools: Option<bool>) -> NormalizedMessage {
    let answer = role == Role::Assistant;
    NormalizedMessage {
        id: id.into(), role, text: NOTHING_DONE.into(), attachments: vec![], create_time: None, model: None, phase: None,
        completion_status: answer.then(|| "finished_successfully".into()), end_turn: answer.then_some(true), tools, effort: None,
    }
}

/// One minute after a turn that ended with `tools`: what was sent into the chat, and what the run waits for.
fn after_turn(tools: Option<bool>, mention: Option<&str>, idle_turns: usize) -> (Vec<String>, Phase, bool) {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new([Answer::Sent].into()), ..Owner::default() });
    let (app, page) = reviewed(directory.path(), &owner, &Arc::<Claude>::default(), "", 0);
    let store = edge::WorkflowEdge { application: &app, selected: tick_edge::selected(&app.workflows).unwrap(), profile: "maha", chat: CHAT };
    let (mut chat, token): (ChatRecord, _) = store.load("maha", CHAT).unwrap();
    chat.runtime.pending.clear();
    chat.runtime.own_ids.insert("u9".into());
    let run = chat.runtime.run.as_mut().unwrap();
    run.expected_user = Some("u9".into());
    run.state.phase = Phase::Waiting;
    run.state.idle_turns = idle_turns;
    chat.version += 1;
    assert!(store.compare_and_set(&chat, token).unwrap());
    let messages = page.messages.into_iter().chain([row("u9", Role::User, None), row("a9", Role::Assistant, tools)]).collect();
    let reading = Ok(Some(ConversationSnapshot { messages, omitted: Some(false), contiguous_tail_start: None }));
    let account = super::tick_loop::Account { mention: mention.map(str::to_owned), ..account() };
    let definition = tick_edge::selected(&app.workflows).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(tick_edge::settle(&app, &definition, &account, CHAT, &reading, &[], T0 + 60_000, None)).unwrap();
    let after = record(&app).runtime;
    let asked = after.pending.iter().any(|intent| matches!(intent.effect, Effect::AskLeader { .. }));
    let sent = owner.calls.lock().unwrap().iter().map(|call| call.2.clone()).collect();
    (sent, after.run.unwrap().state.phase, asked)
}

#[test]
fn a_turn_without_a_tool_call_is_repeated_at_once_without_the_leader() {
    let (sent, phase, asked) = after_turn(Some(false), Some("gptadmin"), 0);
    assert_eq!((sent.len(), phase, asked), (1, Phase::Waiting, false), "{sent:?}");
    assert!(sent[0].contains("@gptadmin") && sent[0].contains(idle_turn::CALL_NOW), "{sent:?}");
}

#[test]
fn table_every_other_turn_goes_to_the_leader() {
    for (name, tools, mention, idle_turns) in [
        ("the turn called a tool", Some(true), Some("gptadmin"), 0),
        ("the read does not know", None, Some("gptadmin"), 0),
        ("the settings name no app: the task may need none", Some(false), None, 0),
        ("the word did not help", Some(false), Some("gptadmin"), idle_turn::MAX_IDLE_TURNS),
    ] {
        let (sent, phase, asked) = after_turn(tools, mention, idle_turns);
        assert!(sent.is_empty() && asked && matches!(phase, Phase::Reviewing { .. }), "{name}: {sent:?} {phase:?}");
    }
}

/// The task as herder's own message opens a chat with it.
const TASK: &str = "Цель: освобождать ресурс по queue_id и довести до PR";

/// The start as the sweep reads it from a chat that `opening` opened and that answered without a call.
fn opened(opening: &str) -> Start {
    let page = [NormalizedMessage { text: opening.into(), ..row("c1", Role::User, None) }, row("a1", Role::Assistant, Some(false))];
    let fresh = ChatRecord { cursor: Some(String::new()), ..ChatRecord::new("maha", CHAT) };
    apply_messages(&fresh, &page, &Default::default()).unwrap().queue.remove(0)
}

fn restarts(start: &Start) -> u32 {
    new_chat::restarts(&start.preceding[0].text)
}

/// `minutes` after the first answer of a chat opened with `opening`: the messages of the new chats, the words sent into
/// this one, and whether the leader was asked.
fn first_answer(opening: &str, minutes: u64) -> (Vec<String>, Vec<String>, bool) {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner {
        answers: Mutex::new([Answer::Sent].into()), creates: Mutex::new([Answer::Sent].into()), ..Owner::default()
    });
    let (app, _) = reviewed(directory.path(), &owner, &Arc::<Claude>::default(), "", 0);
    let store = edge::WorkflowEdge { application: &app, selected: tick_edge::selected(&app.workflows).unwrap(), profile: "maha", chat: CHAT };
    let (mut chat, token): (ChatRecord, _) = store.load("maha", CHAT).unwrap();
    let start = Start { manual_key: chat.active.as_ref().unwrap().start.manual_key.clone(), ..opened(opening) };
    let answer = NormalizedMessage { create_time: Some(T0 as f64 / 1000.0), ..start.previous_answer.clone().unwrap() };
    let messages = vec![start.preceding[0].clone(), answer.clone()];
    chat.runtime.pending.clear();
    chat.active.as_mut().unwrap().start = Start { previous_answer: Some(answer), ..start };
    let run = chat.runtime.run.as_mut().unwrap();
    (run.expected_user, run.goal, run.cursor) = (None, None, "c1".into());
    run.state.phase = Phase::Waiting;
    run.state.results.clear();
    run.state.last_progress_at = T0 / 1000;
    chat.cursor = Some("c1".into());
    chat.version += 1;
    assert!(store.compare_and_set(&chat, token).unwrap());
    let reading = Ok(Some(ConversationSnapshot { messages, omitted: Some(false), contiguous_tail_start: None }));
    let account = super::tick_loop::Account { mention: Some("gptadmin".into()), ..account() };
    let definition = tick_edge::selected(&app.workflows).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(tick_edge::settle(&app, &definition, &account, CHAT, &reading, &[], T0 + minutes * 60_000, None)).unwrap();
    let asked = record(&app).runtime.pending.iter().any(|intent| matches!(intent.effect, Effect::AskLeader { .. } | Effect::AskSummarizer { .. }));
    let created = owner.created.lock().unwrap().iter().map(|call| call.2.clone()).collect();
    let sent = owner.calls.lock().unwrap().iter().map(|call| call.2.clone()).collect();
    (created, sent, asked)
}

/// Live 28.12.2026 22:13-22:40: 9 of 13 new chats called GPT Admin in their first turn, and none of 6 did after a turn
/// that had called nothing, whatever it was told. The same task therefore starts anew in a new chat.
#[test]
fn a_task_whose_first_turn_called_nothing_starts_anew_in_a_new_chat() {
    let (created, sent, asked) = first_answer(&format!("/autopilot\n{TASK}"), 1);
    assert_eq!((created.len(), sent.len(), asked), (1, 0, false), "{created:?} {sent:?}");
    assert!(created[0].starts_with("/autopilot\n") && created[0].ends_with(TASK), "{created:?}");
    let again = opened(&created[0]);
    assert_eq!((restarts(&again), again.moves), (1, 0));
    let (created, ..) = first_answer(&created[0], 1);
    assert_eq!((restarts(&opened(&created[0])), created[0].matches(TASK).count()), (2, 1), "{created:?}");
}

/// A chat that works through commands it writes (`/autopilot` + `@run`) calls no app by design: its answer goes to the
/// leader, and no new chat is opened.
#[test]
fn a_chat_that_works_through_written_commands_is_not_started_anew() {
    let (created, sent, asked) = first_answer(&format!("/autopilot\n@run server-100:/w\n{TASK}"), 1);
    assert_eq!((created.len(), sent.len(), asked), (0, 0, true), "{created:?} {sent:?}");
}

#[test]
fn a_moved_task_keeps_its_moves_when_it_starts_anew() {
    let moved = new_chat::first_message(TASK, "Тест написан", 1);
    let (created, ..) = first_answer(&moved, 1);
    let again = opened(&created[0]);
    assert_eq!((restarts(&again), again.moves), (1, 1), "{created:?}");
    assert!(created[0].contains("Тест написан"));
}
