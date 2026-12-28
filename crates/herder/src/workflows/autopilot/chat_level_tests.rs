use super::{chat_delivery_e2e_tests::{Answer, CHAT, Owner, T0, account, application, record}, chat_level, tick_edge};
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
        page.messages[1].effort = Some("standard".into());
        assert_eq!(chat_level::chat_voice(settings.voice(), &chat, Some(&page)).model, expected);
    }
    let settings = account();
    reply.id = "other".into();
    reply.model = Some("gpt-6-2-thinking-wm".into());
    reply.effort = Some("standard".into());
    page.messages.push(reply);
    assert_eq!(chat_level::chat_voice(settings.voice(), &chat, Some(&page)).model, None);
    let mut later = command;
    later.id = "later".into();
    page.messages.insert(2, later);
    chat.runtime.own_ids.insert("later".into());
    assert_eq!(chat_level::chat_voice(settings.voice(), &chat, Some(&page)).model, None);
    chat.runtime.own_ids.clear();
    chat.runtime.run.as_mut().unwrap().human.push("continue".into());
    assert_eq!(chat_level::chat_voice(settings.voice(), &chat, Some(&page)).model, Some(MEDIUM));
    page.messages[2].model = Some("gpt-6-2".into());
    assert_eq!(chat_level::chat_voice(settings.voice(), &chat, Some(&page)).model, None);
}

#[test]
fn moved_chat_keeps_level_even_after_a_refused_creation() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { creates: Mutex::new([Answer::Refused, Answer::Sent].into()), ..Owner::default() });
    let verdict = r#"{"verdict":"new_chat","next_prompt":"Continue the work","reason":null}"#;
    let (app, mut page) = super::new_chat_e2e_tests::reviewed(directory.path(), &owner, &Arc::default(), verdict, 0);
    let answer = page.messages.last_mut().unwrap();
    (answer.model, answer.effort) = (Some("gpt-6-2-thinking-wm".into()), Some("standard".into()));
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
        (answer.model, answer.effort) = (Some(slug.into()), Some("standard".into()));
        let page = ConversationSnapshot { messages: vec![command.clone(), answer.clone()], omitted: Some(false), contiguous_tail_start: None };
        runtime.block_on(tick_edge::settle(&app, &definition, &account(), CHAT, &Ok(Some(page)), &[], T0 + minute * 60_000, None)).unwrap();
    }
    assert_eq!(*owner.models.lock().unwrap(), vec![Some("6.2 Sol Medium".to_owned()); 2]);
}

#[test]
fn a_remembered_level_holds_for_the_same_turn_of_the_same_run() {
    let chat: super::ChatRecord = serde_json::from_str(include_str!("../../../tests/fixtures/chatgpt-runner/pending_correction.chat_record.json")).unwrap();
    let kept = chat_level::remember(chat.clone(), Some(MEDIUM));
    let model = |chat: &super::ChatRecord, setting: Option<&str>| {
        let settings = super::live::Voice { model: setting, ..Default::default() };
        chat_level::chat_voice(settings, chat, None).model.map(str::to_owned)
    };
    assert_eq!(model(&chat, None), None);
    assert_eq!(model(&kept, None).as_deref(), Some(MEDIUM));
    assert_eq!(model(&kept, Some(INSTANT)).as_deref(), Some(INSTANT), "the settings win");
    assert_eq!(chat_level::remember(kept.clone(), None), kept, "a read without the turn forgets nothing");
    let mut spoke = kept.clone();
    spoke.runtime.run.as_mut().unwrap().human.push("continue".into());
    assert_eq!(model(&spoke, None), None, "the person's next turn may choose another level");
    let mut next = kept;
    next.runtime.run.as_mut().unwrap().state.run_key = "another run".into();
    assert_eq!(model(&next, None), None);
}

/// The shape of the turns recorded on 28.12.2026: comments before the final answer, all on one model and effort.
#[test]
fn correction_after_a_turn_with_comments_goes_out_on_the_level_of_the_picker() {
    let recorded = include_str!("../../../tests/fixtures/chatgpt-runner/level_turn.conversation.json");
    for (slug, effort, expected) in [
        ("gpt-6-2-thinking-wm", Some("standard"), Some(MEDIUM)),
        ("gpt-6-2-thinking-wm", Some("extended"), Some("6.2 Sol High")),
        // The picker of this chat said "Instant": the site alone let the model think.
        ("gpt-6-2-thinking-wm", None, None),
        ("gpt-6-2-thinking-wm", Some("unseen"), None),
        ("gpt-6-2", None, Some(INSTANT)),
        ("gpt-6-2-instant", None, Some(INSTANT)),
    ] {
        let mut page: serde_json::Value = serde_json::from_str(recorded).unwrap();
        for node in page["mapping"].as_object_mut().unwrap().values_mut().filter(|node| node["message"]["author"]["role"] == "assistant") {
            node["message"]["metadata"] = serde_json::json!({"model_slug": slug, "thinking_effort": effort});
        }
        let mut messages = crate::adapters::chatgpt::normalize_conversation("level-turn", &page.to_string()).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let owner = Arc::new(Owner { answers: Mutex::new([Answer::Sent].into()), ..Owner::default() });
        let app = application(directory.path(), &owner);
        let start = record(&app).active.unwrap().start;
        messages.first_mut().unwrap().id = start.preceding.last().unwrap().id.clone();
        messages.last_mut().unwrap().id = start.previous_answer.unwrap().id;
        let page = ConversationSnapshot { messages, omitted: Some(false), contiguous_tail_start: None };
        let definition = tick_edge::selected(&app.workflows).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        runtime.block_on(tick_edge::settle(&app, &definition, &account(), CHAT, &Ok(Some(page)), &[], T0 + 60_000, None)).unwrap();
        assert_eq!(*owner.models.lock().unwrap(), vec![expected.map(str::to_owned)], "{slug} {effort:?}");
    }
}

/// A read keeps the last 180 messages, and a turn above Instant alone holds dozens: the command leaves the read while
/// the run goes on.
#[test]
fn a_correction_keeps_the_level_after_the_command_left_the_read() {
    let directory = tempfile::tempdir().unwrap();
    let owner = Arc::new(Owner { answers: Mutex::new([Answer::Sent].into()), ..Owner::default() });
    let verdict = r#"{"verdict":"continue","next_prompt":"Run the tests","reason":null}"#;
    let (app, mut page) = super::new_chat_e2e_tests::reviewed(directory.path(), &owner, &Arc::default(), verdict, 0);
    let answer = page.messages.last_mut().unwrap();
    (answer.model, answer.effort) = (Some("gpt-6-2-thinking-wm".into()), Some("standard".into()));
    let answer = answer.clone();
    let definition = tick_edge::selected(&app.workflows).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    // The site asked for a pause: the first look reads the page and sends nothing.
    let store = super::edge::WorkflowEdge { application: &app, selected: tick_edge::selected(&app.workflows).unwrap(), profile: "maha", chat: CHAT };
    let (mut chat, token): (super::ChatRecord, _) = super::DiscoveryEdge::load(&store, "maha", CHAT).unwrap();
    chat.runtime.backoff.until_ms = T0 + 90_000;
    chat.version += 1;
    assert!(super::DiscoveryEdge::compare_and_set(&store, &chat, token).unwrap());
    let look = |minute: u64, page: ConversationSnapshot| {
        runtime.block_on(tick_edge::settle(&app, &definition, &account(), CHAT, &Ok(Some(page)), &[], T0 + minute * 60_000, None)).unwrap();
    };
    look(1, page);
    assert!(owner.models.lock().unwrap().is_empty());
    look(2, ConversationSnapshot { contiguous_tail_start: Some(answer.id.clone()), messages: vec![answer], omitted: Some(true) });
    assert_eq!(*owner.models.lock().unwrap(), vec![Some(MEDIUM.to_owned())]);
}
