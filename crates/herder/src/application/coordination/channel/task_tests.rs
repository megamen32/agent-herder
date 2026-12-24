use super::super::{Channel, fold};
use super::*;

const CLOCK: Clock<'static> = Clock {
    now_ms: 5,
    at: "t5",
    new_id: "m-1",
};

fn line(from: &str, id: &str, state: Option<GoalState>) -> TaskLine {
    TaskLine {
        id: id.into(),
        goal: GoalLine {
            from: from.into(),
            state,
            ..GoalLine::default()
        },
        ..TaskLine::default()
    }
}

fn filed(from: &str, text: &str, area: Option<&str>) -> TaskLine {
    let mut filed = line(from, "", Some(GoalState::Open));
    filed.goal.text = Some(text.into());
    filed.area = area.map(Into::into);
    filed
}

fn decide(channel: &Channel, line: TaskLine) -> TaskDecision {
    decide_task(channel, "roadmap", line, &CLOCK).unwrap()
}

/// The file content after each step, as the store would write it.
fn after(content: &str, line: TaskLine) -> (String, TaskDecision) {
    let decision = decide(&fold(content), line);
    let written = decision.line.clone().map_or(String::new(), |l| l + "\n");
    (format!("{content}{written}"), decision)
}

const TEAM: &str = concat!(
    r#"{"type":"join","from":"dot","areas":["*"]}"#,
    "\n",
    r#"{"type":"join","from":"phone","areas":["UserIO","telegram"]}"#,
    "\n",
);

#[test]
fn an_item_goes_to_the_member_of_its_area_and_the_rest_to_the_default_one() {
    let asked = |area| after(TEAM, filed("chat", "broken", area)).1.asked;
    assert_eq!(asked(Some("userio")).as_deref(), Some("phone"));
    assert_eq!(asked(Some("vpn")).as_deref(), Some("dot"));
    assert_eq!(asked(None).as_deref(), Some("dot"));
    let nobody = after("", filed("chat", "broken", None)).1;
    assert_eq!((nobody.asked, nobody.task.assignee), (None, None));
    let own = after(TEAM, filed("dot", "broken", None)).1;
    assert_eq!(own.asked, None, "no letter to oneself");
}

#[test]
fn a_filed_item_is_taken_ticked_and_closed() {
    let (file, new) = after(TEAM, filed("chat", "Calls do not ring", Some("userio")));
    let id = new.task.id.clone();
    assert_eq!(new.task.goal.state, GoalState::Open);
    let channel = fold(&file);
    assert!(channel.skipped.is_empty(), "{file}");
    assert_eq!(channel.tasks[&id], new.task);
    let letter = &channel.posts[0];
    assert_eq!(letter.to, ["phone"]);
    for part in ["Calls do not ring", id.as_str(), "\"state\":\"active\""] {
        assert!(letter.text.contains(part), "{part}: {}", letter.text);
    }

    let (file, taken) = after(&file, line("dot", &id, Some(GoalState::Active)));
    assert_eq!(taken.task.assignee.as_deref(), Some("dot"), "offered is not held");
    let mut done = line("dot", &id.to_uppercase(), Some(GoalState::Done));
    done.goal.note = Some("PR 1".into());
    let (file, closed) = after(&file, done);
    assert_eq!(closed.task.assignee.as_deref(), Some("dot"));
    assert_eq!(closed.task.goal.from, "chat", "who filed it stays");
    assert_eq!(fold(&file).tasks[&id].goal.note.as_deref(), Some("PR 1"));
    assert_eq!(fold(&file).tasks.len(), 1);
}

#[test]
fn a_held_item_is_not_taken_by_accident() {
    let (file, _) = after("", TaskLine {
        id: "X-1".into(),
        ..filed("chat", "one", None)
    });
    let (file, _) = after(&file, line("a", "x-1", Some(GoalState::Active)));
    let (file, second) = after(&file, line("b", "X-1", Some(GoalState::Active)));
    assert_eq!(second.held_by.as_deref(), Some("a"));
    assert_eq!(second.line, None);
    let (file, moved) = after(&file, TaskLine {
        assignee: Some("b".into()),
        ..line("lead", "x-1", None)
    });
    assert_eq!(moved.asked.as_deref(), Some("b"), "handed over with a letter");
    let (_, released) = after(&file, line("b", "x-1", Some(GoalState::Open)));
    assert_eq!(released.task.assignee, None);
}

#[test]
fn filing_the_same_words_twice_keeps_the_work_and_reopens_a_closed_item() {
    let (file, new) = after("", filed("chat", "one", None));
    let (file, _) = after(&file, line("a", &new.task.id, Some(GoalState::Active)));
    let (file, again) = after(&file, filed("chat", "one", None));
    assert_eq!(again.line, None);
    assert_eq!(again.task.assignee.as_deref(), Some("a"));
    let (file, _) = after(&file, line("a", &new.task.id, Some(GoalState::Done)));
    let (_, broken) = after(&file, filed("chat", "one", None));
    assert_eq!(broken.task.goal.state, GoalState::Open);
    let (_, broken) = after(&format!("{TEAM}{file}"), filed("chat", "one", None));
    assert_eq!(broken.asked.as_deref(), Some("dot"), "it broke again: a new letter");
}

#[test]
fn new_words_keep_the_item_and_the_same_call_writes_once() {
    let item = TaskLine {
        id: "x".into(),
        ..filed("chat", "one", None)
    };
    let (file, _) = after("", item);
    let mut words = line("chat", "x", None);
    words.goal.text = Some("one, on Android".into());
    let (file, renamed) = after(&file, words.clone());
    assert_eq!(renamed.task.goal.text, "one, on Android");
    assert_eq!(fold(&file).tasks.len(), 1);
    words.goal.at = Some("later".into());
    assert_eq!(after(&file, words).1.line, None);
}

#[test]
fn waiting_for_the_owner_ends_when_work_goes_on() {
    let item = TaskLine {
        id: "x".into(),
        needs_owner: Some(true),
        ..filed("a", "one", None)
    };
    let (file, waiting) = after("", item);
    assert!(waiting.task.needs_owner);
    let (_, on) = after(&file, line("a", "x", Some(GoalState::Active)));
    assert!(!on.task.needs_owner);
    let (_, done) = after(&file, line("a", "x", Some(GoalState::Done)));
    assert!(!done.task.needs_owner);
}

#[test]
fn refusals_name_the_reason() {
    let code = |line| decide_task(&Channel::default(), "t", line, &CLOCK).unwrap_err();
    assert_eq!(code(line("a", "x", Some(GoalState::Done))), "task_not_found");
    assert_eq!(code(line("a", "", Some(GoalState::Open))), "empty_text");
    assert_eq!(code(line("a", "x y", None)), "invalid_task_id");
    assert_eq!(code(filed("a", "x", Some(&"y".repeat(65)))), "invalid_areas");
}

#[test]
fn hand_written_items_fold() {
    let channel = fold(r#"{"type":"task","id":"x","from":"a","text":"fix"}"#);
    assert!(channel.skipped.is_empty());
    assert_eq!(channel.tasks["x"].goal.state, GoalState::Open);
    assert!(channel.goals.is_empty(), "not a's own goal");
}
