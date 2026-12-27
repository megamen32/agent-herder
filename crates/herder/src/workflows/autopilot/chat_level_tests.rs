use super::{chat_delivery_e2e_tests::{Answer, CHAT, Owner, T0, account, application, record}, tick_edge};
use crate::adapters::chatgpt::passive::ConversationSnapshot;
use std::sync::{Arc, Mutex};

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
