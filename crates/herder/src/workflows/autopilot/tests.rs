use super::*;
use crate::adapters::chatgpt::{NormalizedMessage, Role};
use std::collections::HashSet;

#[test]
fn autopilot_truncated_preceding_history_blocks_start() {
    use crate::adapters::chatgpt::passive::ConversationSnapshot;
    let initial = apply(&record(), &[user("boundary", "hi")]);
    let snapshot = ConversationSnapshot { messages: vec![user("boundary", "hi"), user("next", "/autopilot")], omitted: Some(true), contiguous_tail_start: Some("boundary".into()) };
    let next = apply_complete_snapshot(&initial, &snapshot, false, &HashSet::new()).unwrap();
    assert_eq!(next.cursor.as_deref(), Some("next"));
    assert_eq!(next.queue[0].blocked_reason.as_deref(), Some("Предыдущая история переписки усечена"));
}

#[test]
fn autopilot_blocked_head_stays_queued() {
    let initial = apply(&record(), &[user("boundary", "hi")]);
    let blocked = apply(&initial, &[user("boundary", "hi"), user("first", "/autopilot"), user("second", "/autopilot")]);
    assert!(blocked.queue[0].blocked_reason.is_some());
    assert_eq!(claim_next(&blocked), None);
    let mut unblocked = blocked.clone();
    unblocked.queue[0].blocked_reason = None;
    let claimed = claim_next(&unblocked).unwrap();
    assert_eq!(claimed.active.unwrap().start.command_id, "first");
    assert_eq!(claimed.queue.len(), 1);
}

#[test]
fn autopilot_role_reservation_is_atomic_with_chat_cas() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = crate::workflows::WorkflowRepository::open(tmp.path().join("workflows.json")).unwrap();
    let reserve = |chat: &str, worker: &str| {
        let (mut record, token) = edge::load_chat(&repo, "autopilot", "p", chat, None).unwrap();
        let start = Start { command_id: "a".into(), manual_key: manual_key("p", chat, "a"), hint: None, goal: None, preceding: vec![], previous_answer: None, blocked_reason: None, moves: 0 };
        record.active = Some(Active { start, off_requested: false, run_id: None });
        record.roles = Some(roles::Reservation { worker: worker.into(), summarizer: "s".into(), leader: "l".into() });
        record.version += 1;
        (record, token)
    };
    let (a, a_token) = reserve("a", "w");
    let (b, b_token) = reserve("b", "w");
    assert!(edge::save_chat(&repo, "autopilot", &a, a_token, None).unwrap());
    assert!(!edge::save_chat(&repo, "autopilot", &b, b_token, None).unwrap());
    assert!(edge::load_chat(&repo, "autopilot", "p", "b", None).unwrap().0.roles.is_none());
    let mut released = a.clone();
    released.roles = None;
    released.active = None;
    released.version += 1;
    let (_, token) = edge::load_chat(&repo, "autopilot", "p", "a", None).unwrap();
    assert!(edge::save_chat(&repo, "autopilot", &released, token, None).unwrap());
    assert!(edge::save_chat(&repo, "autopilot", &b, b_token, None).unwrap());
}

#[test]
fn autopilot_snapshot_completeness_requires_flag_and_cursor() {
    use crate::adapters::chatgpt::passive::{ConversationSnapshot, snapshot_complete};
    let messages = vec![user("boundary", "hi"), user("next", "/autopilot")];
    for (omitted, tail, cursor, expected) in [
        (Some(false), None, Some("boundary"), true),
        (Some(true), Some("boundary"), Some("boundary"), true),
        (Some(true), Some("next"), Some("boundary"), false),
        (Some(true), None, Some("boundary"), false),
        (None, Some("boundary"), Some("boundary"), false),
        (Some(false), None, Some("missing"), false),
        (Some(true), Some("boundary"), Some(""), false),
    ] {
        assert_eq!(snapshot_complete(omitted, tail, cursor, &messages), expected);
    }
    let snapshot = ConversationSnapshot { messages, omitted: Some(false), contiguous_tail_start: None };
    let initial = apply(&record(), &[user("boundary", "hi")]);
    assert!(apply_complete_snapshot(&initial, &snapshot, false, &HashSet::new()).is_ok());
    let incomplete = ConversationSnapshot { omitted: Some(true), ..snapshot };
    assert!(apply_complete_snapshot(&initial, &incomplete, false, &HashSet::new()).is_err());
    assert!(apply_complete_snapshot(&record(), &incomplete, false, &HashSet::new()).is_ok());
}

#[test]
fn autopilot_retry_decision_checks_lifetime_not_derived_leader() {
    let args = serde_json::json!({"x":1});
    let meta = serde_json::json!({"args":args,"requested_cpu_limit_ms":null,"leader":{"session_ref":"derived"},"definition_revision":1,"definition_lifetime":null});
    assert!(retry_matches(&meta, &args, None));
    assert!(!retry_matches(&meta, &args, Some(1)));
    assert!(!retry_matches(&meta, &serde_json::json!({"x":2}), None));
}

#[tokio::test]
async fn autopilot_retry_with_source_leader_and_deleted_workflow() {
    let tmp = tempfile::tempdir().unwrap();
    let app = crate::workflows::WorkflowApplication::open(&tmp.path().join("owner.db")).unwrap();
    let source = "export const leader = { session_ref: 'test-leader' }; export default async function main() { return 1; }";
    let selected = app.workflows.save_source("sample", source, Some(0)).unwrap();
    let edge = edge::WorkflowEdge { application: &app, selected: selected.clone(), profile: "p", chat: "c" };
    let start = apply(&apply(&record(), &[user("boundary", "hi")]), &[user("boundary", "hi"), user("a", "/autopilot")]).queue.remove(0);
    let first = edge.admit(&start).unwrap();
    assert_eq!(edge.admit(&start).unwrap(), first);
    app.workflows.delete("sample", selected.revision).unwrap();
    let successor = app.workflows.save_source("sample", source, Some(0)).unwrap();
    assert!(edge.admit(&start).is_err(), "a stale edge of a deleted definition is refused");
    // The chat-run job belongs to its start, not to the discovery revision, so a retry gets it back.
    let next = edge::WorkflowEdge { application: &app, selected: successor, profile: "p", chat: "c" };
    assert_eq!(next.admit(&start).unwrap(), first);
    let mut new_start = start.clone();
    new_start.command_id = "new".into();
    new_start.manual_key = manual_key("p", "c", "new");
    next.admit(&new_start).unwrap();
    assert!(edge.admit(&new_start).is_err());
}

#[test]
fn autopilot_cas_token_distinguishes_deletion_and_workflow_lifetime() {
    let live = CasToken { revision: 4, existed: true, lifetime: None };
    let deleted = CasToken { existed: false, ..live };
    assert_eq!(cas_decision(live, deleted), None);
    assert_eq!(cas_decision(deleted, deleted), Some(5));
    assert_eq!(cas_decision(live, CasToken { revision: 5, ..live }), None);
    assert_eq!(cas_decision(live, CasToken { lifetime: Some(3), ..live }), None);
}

#[tokio::test]
async fn autopilot_retry_after_definition_change_returns_same_job() {
    let tmp = tempfile::tempdir().unwrap();
    let app = crate::workflows::WorkflowApplication::open(&tmp.path().join("owner.db")).unwrap();
    let selected = app.workflows.save_source("sample", "async function main() { return 1; }", Some(0)).unwrap();
    let edge = edge::WorkflowEdge { application: &app, selected: selected.clone(), profile: "p", chat: "c" };
    let start = apply(&apply(&record(), &[user("boundary", "hi")]), &[user("boundary", "hi"), user("a", "/autopilot")]).queue.remove(0);
    let first = edge.admit(&start).unwrap();
    app.workflows.save_source("sample", "async function main() { return 2; }", Some(selected.revision)).unwrap();
    assert_eq!(edge.admit(&start).unwrap(), first);
    let mut other = start.clone(); other.command_id = "other".into(); other.manual_key = manual_key("p", "c", "other");
    assert!(edge.admit(&other).is_err(), "a new run needs the current definition");
}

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
    let (_, token) = edge::load_chat(&repository, "autopilot", "p", "c", None).unwrap();
    assert!(edge::save_chat(&repository, "autopilot", &record, token, None).unwrap());
    assert!(!edge::save_chat(&repository, "autopilot", &record, token, None).unwrap());
    assert_eq!(edge::load_chat(&repository, "autopilot", "p", "c", None).unwrap().0, record);
}

#[test]
fn autopilot_recreate_deleted_chat_preserves_revision_fence() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = crate::workflows::WorkflowRepository::open(tmp.path().join("workflows.json")).unwrap();
    let first = apply(&record(), &[user("old", "hello")]);
    let (_, initial) = edge::load_chat(&repo, "autopilot", "p", "c", None).unwrap();
    assert!(edge::save_chat(&repo, "autopilot", &first, initial, None).unwrap());
    let (_, stale) = edge::load_chat(&repo, "autopilot", "p", "c", None).unwrap();
    let key = repo.list_state("autopilot").unwrap()[0].key.clone();
    repo.delete_state("autopilot", &key, first.version).unwrap();
    let (fresh, absent) = edge::load_chat(&repo, "autopilot", "p", "c", None).unwrap();
    assert_eq!(fresh.version, first.version);
    assert!(fresh.cursor.is_none());
    let recreated = apply(&fresh, &[user("new", "hello")]);
    assert!(!edge::save_chat(&repo, "autopilot", &recreated, stale, None).unwrap());
    assert!(edge::save_chat(&repo, "autopilot", &recreated, absent, None).unwrap());
    assert_eq!(edge::load_chat(&repo, "autopilot", "p", "c", None).unwrap().0, recreated);
    assert!(!edge::save_chat(&repo, "autopilot", &first, initial, None).unwrap());
}

#[test]
fn autopilot_deleted_workflow_state_is_not_inherited() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = crate::workflows::WorkflowRepository::open(tmp.path().join("workflows.json")).unwrap();
    let selected = repo.save_source("sample", "async function main() { return 1; }", Some(0)).unwrap();
    let (_, initial) = edge::load_chat(&repo, "sample", "p", "c", Some(selected.revision)).unwrap();
    let old = apply(&record(), &[user("old", "secret")]);
    assert!(edge::save_chat(&repo, "sample", &old, initial, Some(selected.revision)).unwrap());
    let (_, stale) = edge::load_chat(&repo, "sample", "p", "c", Some(selected.revision)).unwrap();
    repo.delete("sample", selected.revision).unwrap();
    let successor = repo.save_source("sample", "async function main() { return 1; }", Some(0)).unwrap();
    assert!(edge::load_chat(&repo, "sample", "p", "c", Some(selected.revision)).is_err());
    let (fresh, token) = edge::load_chat(&repo, "sample", "p", "c", Some(successor.revision)).unwrap();
    assert!(fresh.cursor.is_none());
    assert_ne!(stale.lifetime, token.lifetime);
    let next = apply(&fresh, &[user("new", "hello")]);
    assert!(!edge::save_chat(&repo, "sample", &next, stale, Some(successor.revision)).unwrap());
    assert!(edge::save_chat(&repo, "sample", &next, token, Some(successor.revision)).unwrap());
}

#[test]
fn autopilot_admission_rejects_changed_definition() {
    let tmp = tempfile::tempdir().unwrap();
    let app = crate::workflows::WorkflowApplication::open(&tmp.path().join("owner.db")).unwrap();
    let selected = app.workflows.save_source("sample", "async function main() { return 1; }", Some(0)).unwrap();
    app.workflows.save_source("sample", "async function main() { return 2; }", Some(selected.revision)).unwrap();
    let edge = edge::WorkflowEdge { application: &app, selected, profile: "p", chat: "c" };
    let start = apply(&apply(&record(), &[user("boundary", "hi")]), &[user("boundary", "hi"), user("a", "/autopilot")]).queue.remove(0);
    assert!(edge.admit(&start).is_err());
    assert!(app.jobs.list().unwrap().is_empty());
}

fn msg(id: &str, role: Role, text: &str) -> NormalizedMessage {
    NormalizedMessage { question: None,
        id: id.into(),
        role,
        text: text.into(),
        attachments: vec![],
        create_time: None,
        model: None,
        phase: None,
        completion_status: None,
        end_turn: None, tools: None, effort: None,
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
    let mut active = apply(&first, &[user("boundary", "hi"), answer("answer"), user("a", "/autopilot")]);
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
    let active_key = after.active.as_ref().unwrap().start.manual_key.clone();
    let (_, action) = off::deliver_off(&after, crate::adapters::chatgpt::autopilot_loop::State::new(active_key, 0));
    assert!(matches!(action, crate::adapters::chatgpt::autopilot_loop::Action::Stop { .. }));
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
        &[user("x", "hi"), answer("answer"), user("a", "/autopilot test")],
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

fn awaiting_start(command: &str) -> Start {
    Start {
        command_id: command.into(),
        manual_key: manual_key("p", "c", command),
        hint: None,
        goal: None,
        preceding: vec![],
        previous_answer: None,
        blocked_reason: None,
        moves: 0,
    }
}
fn unfinished(id: &str) -> NormalizedMessage {
    let mut m = msg(id, Role::Assistant, "partial");
    m.end_turn = Some(false);
    m
}

#[test]
fn autopilot_awaiting_start_takes_the_first_answer_after_its_command() {
    let command = user("cmd", "/autopilot\ntask");
    let cases: Vec<(Vec<NormalizedMessage>, Option<&str>, Option<&str>)> = vec![
        (vec![command.clone()], None, None),
        (vec![command.clone(), unfinished("r1")], None, None),
        (vec![command.clone(), answer("r1"), answer("r2")], Some("r1"), None),
        (vec![user("other", "hi"), answer("r1")], None, Some(TRUNCATED)),
    ];
    for (messages, expected, blocked) in cases {
        let mut queue = vec![awaiting_start("cmd")];
        fill_awaiting(&mut queue, &messages);
        assert_eq!(queue[0].previous_answer.as_ref().map(|m| m.id.as_str()), expected);
        assert_eq!(queue[0].blocked_reason.as_deref(), blocked);
        assert_eq!(queue[0].is_awaiting(), expected.is_none() && blocked.is_none());
    }
}

#[test]
fn autopilot_start_answer_table() {
    let context = |opens_chat: bool, result: Option<NormalizedMessage>, preceding: Vec<NormalizedMessage>| InitialContext {
        preceding,
        hint: None,
        goal: None,
        result,
        blocked_reason: None,
        opens_chat,
    };
    let cases = vec![
        (context(true, None, vec![]), None, None, None),
        (context(true, Some(answer("r1")), vec![]), None, Some("r1"), None),
        (context(false, None, vec![answer("r0")]), None, Some("r0"), None),
        (context(false, None, vec![]), None, None, Some(MISSING_ANSWER)),
    ];
    for (ctx, saved, expected, reason) in cases {
        let (answer_found, blocked) = start_answer(&ctx, saved);
        assert_eq!(answer_found.as_ref().map(|m| m.id.as_str()), expected);
        assert_eq!(blocked.as_deref(), reason);
    }
}

#[test]
fn autopilot_goal_waits_for_its_own_answer_and_replaces_the_active_run() {
    let mut chat = record();
    chat.cursor = Some("boundary".into());
    chat.active = Some(Active { start: awaiting_start("old"), off_requested: false, run_id: None });
    let messages = |more: Vec<NormalizedMessage>| [vec![user("boundary", "hi"), answer("before"), user("cmd", "/goal ship")], more].concat();
    let next = apply(&chat, &messages(vec![]));
    assert!(next.active.as_ref().unwrap().off_requested, "the new goal ends the old run");
    assert_eq!(next.queue.len(), 1);
    assert_eq!((next.queue[0].goal.as_deref(), next.queue[0].is_awaiting()), (Some("ship"), true));
    let next = apply(&next, &messages(vec![answer("after")]));
    assert_eq!(next.queue[0].previous_answer.as_ref().unwrap().id, "after");
}

#[test]
fn autopilot_goal_does_not_need_the_truncated_history() {
    use crate::adapters::chatgpt::passive::ConversationSnapshot;
    let mut chat = record();
    chat.cursor = Some("boundary".into());
    for (text, blocked) in [("/goal ship", false), ("/autopilot", true)] {
        let messages = vec![user("boundary", "hi"), answer("before"), user("cmd", text)];
        let snapshot = ConversationSnapshot { messages, omitted: Some(true), contiguous_tail_start: Some("boundary".into()) };
        let next = apply_complete_snapshot(&chat, &snapshot, false, &HashSet::new()).unwrap();
        assert_eq!(next.queue[0].blocked_reason.is_some(), blocked, "{text}");
    }
}
