use super::{
    ChatRecord, DiscoveryEdge, Start, apply_messages,
    chat_delivery_e2e_tests::{Answer, CHAT, Claude, Owner, T0, account, record},
    edge, new_chat_e2e_tests::reviewed, tick::Effect, tick_edge,
};
use crate::adapters::chatgpt::{NormalizedMessage, Role, autopilot_loop::Phase, passive::ConversationSnapshot};
use std::sync::{Arc, Mutex};

/// The recorded answer of chat 6b2f83cf.
const NOTHING_DONE: &str = "Фактическое чтение `mcp_deliver/port.rs` через GPT Admin в этом ходе не выполнено. Результата вызова нет.";

fn row(id: &str, role: Role, tools: Option<bool>) -> NormalizedMessage {
    let answer = role == Role::Assistant;
    NormalizedMessage { question: None,
        id: id.into(), role, text: NOTHING_DONE.into(), attachments: vec![], create_time: None, model: None, phase: None,
        completion_status: answer.then(|| "finished_successfully".into()), end_turn: answer.then_some(true), tools, effort: None,
    }
}

/// One minute after a turn that ended with `tools`: what was sent into the chat, and what the run waits for.
fn after_turn(tools: Option<bool>, mention: Option<&str>) -> (Vec<String>, Phase, bool) {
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
fn table_every_other_turn_goes_to_the_leader() {
    for (name, tools, mention) in [
        ("the turn called a tool", Some(true), Some("gptadmin")),
        ("the read does not know", None, Some("gptadmin")),
        ("the settings name no app: the task may need none", Some(false), None),
        ("no tool call", Some(false), Some("gptadmin")),
    ] {
        let (sent, phase, asked) = after_turn(tools, mention);
        assert!(sent.is_empty() && asked && matches!(phase, Phase::Reviewing { .. }), "{name}: {sent:?} {phase:?}");
    }
}

/// The task as herder's own message opens a chat with it.
const TASK: &str = "Цель: освобождать ресурс по queue_id и довести до PR";

/// The start as the sweep reads it from a chat that `opening` opened and that answered without a call.
fn opened(opening: &str) -> Start {
    let mut page = [NormalizedMessage { text: opening.into(), ..row("c1", Role::User, None) }, row("a1", Role::Assistant, Some(false))];
    page[1].text = format!("DONE: {NOTHING_DONE}");
    let fresh = ChatRecord { cursor: Some(String::new()), ..ChatRecord::new("maha", CHAT) };
    apply_messages(&fresh, &page, &Default::default()).unwrap().queue.remove(0)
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

/// A chat that works through commands it writes (`/autopilot` + `@run`) calls no app by design: its answer goes to the
/// leader, and no new chat is opened.
#[test]
fn a_chat_that_works_through_written_commands_is_not_started_anew() {
    let (created, sent, asked) = first_answer(&format!("/autopilot\n@run server-100:/w\n{TASK}"), 1);
    assert_eq!((created.len(), sent.len(), asked), (0, 0, true), "{created:?} {sent:?}");
}
