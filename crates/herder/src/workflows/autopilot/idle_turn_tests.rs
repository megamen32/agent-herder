//! A turn without a single tool call. Live 26.12.2026 12:00-12:15, three tasks in a row: the executor saw GPT Admin, called
//! nothing and answered in two seconds; the leader wrote a long correction, then moved the task to a new chat, twice, and
//! the run asked for a person. A short word in the same chat brought the call in most chats. The production
//! `tick_edge::settle` over a real store.
use super::{
    ChatRecord, DiscoveryEdge,
    chat_delivery_e2e_tests::{Answer, CHAT, Claude, Owner, T0, account, record},
    edge, idle_turn, new_chat_e2e_tests::reviewed, tick::Effect, tick_edge,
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
fn an_instant_turn_without_tool_metadata_is_repeated_at_once_without_the_leader() {
    let (sent, phase, asked) = after_turn(None, Some("gptadmin"), 0);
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
