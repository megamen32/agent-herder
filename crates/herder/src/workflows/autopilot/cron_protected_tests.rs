use super::*;
use serde_json::json;

#[test]
fn autopilot_cron_protected_chats_table() {
    use crate::workflows::autopilot::{Active, Start};
    let start = Start { command_id: "cmd".into(), manual_key: "key".into(), hint: None, goal: None, preceding: Vec::new(), previous_answer: None, blocked_reason: None, moves: 0 };
    let record = |profile: &str, chat: &str, change: &dyn Fn(&mut ChatRecord)| {
        let mut record = ChatRecord::new(profile, chat);
        change(&mut record);
        serde_json::to_value(record).unwrap()
    };
    let idle = |_: &mut ChatRecord| {};
    let active = |r: &mut ChatRecord| r.active = Some(Active { start: start.clone(), off_requested: false, run_id: None });
    let queued = |r: &mut ChatRecord| r.queue = vec![start.clone()];
    let running = |r: &mut ChatRecord| r.runtime.run = Some(crate::workflows::autopilot::tick::Run {
        state: crate::adapters::chatgpt::autopilot_loop::State::new("k".into(), 0),
        cursor: "cmd".into(), expected_user: None, human: vec![], goal: None, result: String::new(), callback: None,
        reservation: crate::workflows::autopilot::roles::Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() },
        progress: None, declared: None, command_ms: None, facts: None,
    });
    let records = vec![
        record("maha", "idle", &idle),
        record("maha", "active", &active),
        record("maha", "queued", &queued),
        record("maha", "running", &running),
        record("other", "elsewhere", &active),
        json!("not a chat record"),
    ];
    assert_eq!(protected_chats("maha", &records), vec!["active".to_owned(), "queued".to_owned(), "running".to_owned()]);
    assert!(protected_chats("nobody", &records).is_empty());
}
