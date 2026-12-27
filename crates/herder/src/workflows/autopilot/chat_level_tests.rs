use super::{chat_delivery_e2e_tests::{Answer, CHAT, Owner, T0, account, application, record}, tick_edge};
use crate::adapters::chatgpt::passive::ConversationSnapshot;
use std::sync::{Arc, Mutex};

const MEDIUM: &str = "6.2 Sol Medium";
const INSTANT: &str = "6.2 Sol Instant";

#[test]
fn only_the_human_turn_selects_a_level() {
    let mut chat: super::ChatRecord = serde_json::from_str(include_str!("../../../tests/fixtures/chatgpt-runner/pending_correction.chat_record.json")).unwrap();
    let start = &chat.active.as_ref().unwrap().start;
    let command = start.preceding.last().unwrap().clone();
    let mut reply = start.previous_answer.clone().unwrap();
    reply.text = "6.2 Sol Medium gpt-6-2-thinking-wm".into();
    let mut page = ConversationSnapshot { messages: vec![command.clone(), reply.clone()], omitted: Some(false), contiguous_tail_start: None };
    for (setting, slug, expected) in [
        (Some(INSTANT), Some("gpt-6-2-thinking-wm"), Some(INSTANT)),
        (None, Some("gpt-6-2-thinking-wm"), Some(MEDIUM)),
        (None, Some("gpt-6-2"), Some(INSTANT)),
        (None, Some("unknown"), None),
        (None, None, None),
    ] {
        let mut settings = account();
        settings.model = setting.map(str::to_owned);
        page.messages[1].model = slug.map(str::to_owned);
        assert_eq!(tick_edge::chat_voice(&settings, &chat, Some(&page)).model, expected);
    }
    let settings = account();
    reply.id = "other".into();
    reply.model = Some("gpt-6-2-thinking-wm".into());
    page.messages.push(reply);
    assert_eq!(tick_edge::chat_voice(&settings, &chat, Some(&page)).model, None);
    let mut later = command;
    later.id = "later".into();
    page.messages.insert(2, later);
    chat.runtime.own_ids.insert("later".into());
    assert_eq!(tick_edge::chat_voice(&settings, &chat, Some(&page)).model, None);
    chat.runtime.own_ids.clear();
    chat.runtime.run.as_mut().unwrap().human.push("continue".into());
    assert_eq!(tick_edge::chat_voice(&settings, &chat, Some(&page)).model, Some(MEDIUM));
    page.messages[2].model = Some("gpt-6-2".into());
    assert_eq!(tick_edge::chat_voice(&settings, &chat, Some(&page)).model, None);
}

#[test]
fn moved_chat_keeps_level_even_after_a_refused_creation() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { creates: Mutex::new([Answer::Refused, Answer::Sent].into()), ..Owner::default() });
    let verdict = r#"{"verdict":"new_chat","next_prompt":"Continue the work","reason":null}"#;
    let (app, mut page) = super::new_chat_e2e_tests::reviewed(directory.path(), &owner, &Arc::default(), verdict, 0);
    page.messages.last_mut().unwrap().model = Some("gpt-6-2-thinking-wm".into());
    let definition = tick_edge::selected(&app.workflows).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    for minute in 1..=3 {
        runtime.block_on(tick_edge::settle(&app, &definition, &account(), CHAT, &Ok(Some(page.clone())), &[], T0 + minute * 60_000, None)).unwrap();
    }
    assert_eq!(*owner.models.lock().unwrap(), vec![Some(MEDIUM.to_owned()); 2]);
}

#[test]
fn recorded_correction_keeps_the_level_of_the_command_answer() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new([Answer::Unknown, Answer::Sent].into()), ..Owner::default() });
    let app = application(directory.path(), &owner);
    let start = record(&app).active.unwrap().start;
    let mut command = start.preceding.last().unwrap().clone();
    command.text = "/autopilot".into();
    let mut answer = start.previous_answer.unwrap();
    let definition = tick_edge::selected(&app.workflows).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    for (minute, slug) in [(1, "gpt-6-2-thinking-wm"), (2, "gpt-6-2")] {
        answer.model = Some(slug.into());
        let page = ConversationSnapshot { messages: vec![command.clone(), answer.clone()], omitted: Some(false), contiguous_tail_start: None };
        runtime.block_on(tick_edge::settle(&app, &definition, &account(), CHAT, &Ok(Some(page)), &[], T0 + minute * 60_000, None)).unwrap();
    }
    assert_eq!(*owner.models.lock().unwrap(), vec![Some("6.2 Sol Medium".to_owned()); 2]);
}
