use super::*;
use crate::adapters::chatgpt::{NormalizedMessage, Role};
use std::collections::HashSet;

#[test]
fn autopilot_incomplete_tail_never_advances_past_a_possible_off() {
    let first = apply(&record(), &[user("boundary", "hi")]);
    let tail = [user("boundary", "hi"), user("b", "/autopilot")];
    assert!(apply_complete_messages(&first, &tail, &HashSet::new(), false).is_err());
    assert_eq!(first.cursor.as_deref(), Some("boundary"));
    let next = apply_complete_messages(&first, &tail, &HashSet::new(), true).unwrap();
    assert_eq!(next.cursor.as_deref(), Some("b"));
}

#[test]
fn autopilot_repository_cas_rejects_stale_record() {
    let tmp = tempfile::tempdir().unwrap();
    let repository = crate::workflows::WorkflowRepository::open(tmp.path().join("workflows.json")).unwrap();
    let mut record = record();
    record.version = 1;
    assert!(edge::save_chat(&repository, "autopilot", &record, 0).unwrap());
    assert!(!edge::save_chat(&repository, "autopilot", &record, 0).unwrap());
    assert_eq!(edge::load_chat(&repository, "autopilot", "p", "c").unwrap(), Some(record));
}

fn msg(id: &str, role: Role, text: &str) -> NormalizedMessage {
    NormalizedMessage {
        id: id.into(),
        role,
        text: text.into(),
        attachments: vec![],
        create_time: None,
        model: None,
        phase: None,
        completion_status: None,
        end_turn: None,
    }
}
fn user(id: &str, text: &str) -> NormalizedMessage {
    msg(id, Role::User, text)
}
fn answer(id: &str) -> NormalizedMessage {
    let mut m = msg(id, Role::Assistant, "answer");
    m.completion_status = Some("finished_successfully".into());
    m.end_turn = Some(true);
    m
}
fn record() -> ChatRecord {
    ChatRecord::new("p", "c")
}
fn apply(record: &ChatRecord, messages: &[NormalizedMessage]) -> ChatRecord {
    apply_messages(record, messages, &HashSet::new()).unwrap()
}

#[test]
fn autopilot_first_boundary_and_two_ticks() {
    let a = user("old", "/autopilot");
    let first = apply(&record(), &[a.clone()]);
    assert!(first.queue.is_empty());
    let next = apply(&first, &[a, user("new", "/autopilot")]);
    assert_eq!(next.queue.len(), 1);
    assert_eq!(next.queue[0].manual_key, manual_key("p", "c", "new"));
    assert_eq!(apply(&next, &[user("new", "/autopilot")]).queue.len(), 1);
}

#[test]
fn autopilot_off_cancels_only_earlier_starts() {
    let first = apply(&record(), &[user("boundary", "hi")]);
    let mut active = apply(&first, &[user("boundary", "hi"), user("a", "/autopilot")]);
    active = claim_next(&active).unwrap();
    let after = apply(
        &active,
        &[
            user("a", "/autopilot"),
            user("off1", "/autopilot off"),
            user("b", "/autopilot"),
        ],
    );
    assert!(after.active.as_ref().unwrap().off_requested);
    assert_eq!(after.queue.len(), 1);
    let after = apply(
        &after,
        &[user("b", "/autopilot"), user("off2", "/autopilot off")],
    );
    assert!(after.queue.is_empty());
    let after = apply(
        &after,
        &[user("off2", "/autopilot off"), user("c", "/autopilot")],
    );
    assert_eq!(after.queue[0].command_id, "c");
}

#[test]
fn autopilot_saved_visible_and_missing_answers() {
    let saved = answer("saved");
    let visible = answer("visible");
    assert_eq!(previous_answer(&[], Some(&saved)), Ok(saved.clone()));
    assert_eq!(
        previous_answer(&[visible.clone()], Some(&saved)),
        Ok(visible)
    );
    assert_eq!(previous_answer(&[], None), Err(MISSING_ANSWER));
}

#[test]
fn autopilot_boundary_loss_and_own_delivery() {
    let mut r = record();
    r.cursor = Some("lost".into());
    assert!(apply_messages(&r, &[user("new", "/autopilot")], &HashSet::new()).is_err());
    r.cursor = Some("".into());
    assert!(
        apply_messages(
            &r,
            &[user("own", "/autopilot")],
            &HashSet::from(["own".into()])
        )
        .unwrap()
        .queue
        .is_empty()
    );
}

#[test]
fn autopilot_admission_retry_keeps_key_and_arguments() {
    let r = apply(
        &apply(&record(), &[user("x", "hi")]),
        &[user("x", "hi"), user("a", "/autopilot test")],
    );
    let claimed = claim_next(&r).unwrap();
    assert_eq!(claim_next(&claimed), None);
    assert_eq!(
        claimed.active.as_ref().unwrap().start.manual_key,
        manual_key("p", "c", "a")
    );
    assert_eq!(claimed.clone().active, claimed.active);
    assert_ne!(manual_key("p", "c", "a"), manual_key("p", "ca", ""));
}
