use super::super::{model::Channel, parse::fold, personal::{self, Refusal}};

fn decide_goal(channel: &Channel, line: GoalLine) -> Result<(Goal, Option<String>), Code> {
    let outcome = personal::decide(channel, line, None, None, "m-1");
    match outcome.result {
        Ok(saved) => Ok((saved.goal, outcome.line)),
        Err(Refusal::Code(code)) => Err(code),
        Err(Refusal::Ambiguous(_)) => panic!("test has only one goal"),
    }
}
use super::*;

fn line(text: Option<&str>, state: Option<GoalState>) -> GoalLine {
    GoalLine {
        from: "a".into(),
        text: text.map(Into::into),
        state,
        ..GoalLine::default()
    }
}

fn todo(text: &str, state: TodoState) -> Todo {
    Todo {
        text: text.into(),
        state,
    }
}

#[test]
fn a_line_changes_only_what_it_names() {
    let start = GoalLine {
        check: Some("tests pass".into()),
        todos: Some(vec![todo("one", TodoState::Pending)]),
        session: Some("session:1".into()),
        at: Some("t1".into()),
        ..line(Some("ship"), None)
    };
    let goal = next_goal(None, start).unwrap();
    assert_eq!(goal.state, GoalState::Active);

    let blocked = GoalLine {
        note: Some("no access".into()),
        at: Some("t2".into()),
        ..line(None, Some(GoalState::Blocked))
    };
    let goal = next_goal(Some(&goal), blocked).unwrap();
    assert_eq!(goal.text, "ship");
    assert_eq!(goal.check.as_deref(), Some("tests pass"));
    assert_eq!(goal.todos.len(), 1);
    assert_eq!(goal.note.as_deref(), Some("no access"));
    assert_eq!(goal.since.as_deref(), Some("t1"));
    assert_eq!(goal.at.as_deref(), Some("t2"));

    let resumed = next_goal(Some(&goal), line(None, Some(GoalState::Active))).unwrap();
    assert_eq!(resumed.note, None, "the old reason goes with the old state");

    let other = next_goal(Some(&goal), line(Some("next"), None)).unwrap();
    assert_eq!((other.state, other.todos.len()), (GoalState::Active, 0));
    assert_eq!(other.check, None);
    assert_eq!(other.session.as_deref(), Some("session:1"));
}

#[test]
fn a_closed_goal_reopens_by_its_text_but_not_by_a_repeated_report() {
    let done = next_goal(None, line(Some("ship"), Some(GoalState::Done))).unwrap();
    let again = next_goal(Some(&done), line(Some("ship"), None)).unwrap();
    assert_eq!(again.state, GoalState::Active);
    let report = next_goal(Some(&done), line(Some("ship"), Some(GoalState::Done))).unwrap();
    assert_eq!(report, done);
    assert_eq!(next_goal(None, line(None, Some(GoalState::Done))), None);
}

#[test]
fn the_same_call_writes_once() {
    let set = GoalLine {
        at: Some("t1".into()),
        ..line(Some("ship"), None)
    };
    let (_, written) = decide_goal(&Channel::default(), set.clone()).unwrap();
    let channel = fold(&written.unwrap());
    let later = GoalLine {
        at: Some("t2".into()),
        ..set
    };
    let (goal, written) = decide_goal(&channel, later).unwrap();
    assert_eq!(written, None);
    assert_eq!(goal.at.as_deref(), Some("t1"));
}

#[test]
fn refusals_name_the_reason() {
    let channel = Channel::default();
    let code = |line: GoalLine| decide_goal(&channel, line).unwrap_err();
    assert_eq!(code(line(None, Some(GoalState::Done))), "goal_not_set");
    assert_eq!(code(line(Some(" "), None)), "empty_text");
    assert_eq!(
        code(line(Some(&"x".repeat(MAX_TEXT_BYTES + 1)), None)),
        "text_too_long"
    );
    let todos = |todos| GoalLine {
        todos: Some(todos),
        ..line(Some("ship"), None)
    };
    assert_eq!(
        code(todos(vec![todo("", TodoState::Pending)])),
        "invalid_todo"
    );
    assert_eq!(
        code(todos(vec![todo("x", TodoState::Pending); MAX_TODOS + 1])),
        "too_many_todos"
    );
    let stranger = GoalLine {
        from: "a b".into(),
        ..line(Some("ship"), None)
    };
    assert_eq!(code(stranger), "invalid_member");
}

#[test]
fn hand_written_lines_fold_beside_letters() {
    let channel = fold(concat!(
        r#"{"from":"b","text":"hi"}"#,
        "\n",
        r#"{"type":"goal","from":"a","text":"ship","todos":[{"text":"one","state":"done"},{"text":"two"}]}"#,
        "\n",
        r#"{"type":"goal","from":"c","state":"done"}"#,
        "\n",
        r#"{"type":"goal","from":"a","state":"completed"}"#,
    ));
    assert_eq!(channel.skipped, vec![3], "c has no goal to close");
    assert_eq!((channel.posts.len(), channel.last_seq), (1, 1));
    let goal = &channel.goals["a"];
    assert_eq!(goal.state, GoalState::Done);
    assert_eq!(
        goal.todos,
        vec![
            todo("one", TodoState::Completed),
            todo("two", TodoState::Pending)
        ]
    );
    assert!(channel.members.contains_key("a"), "others can write to a");
}

#[test]
fn legacy_writes_after_rollback_cannot_overwrite_new_goals() {
    let old = r#"{"type":"goal","from":"a","text":"old","session":"session:other"}"#;
    let channel = fold(old);
    let change = personal::decide(&channel, line(Some("new"), None), None, Some("chat"), "m-1");
    let opened = change.result.unwrap().goal;
    assert_eq!(opened.id.as_deref(), Some("g-1"));
    let event = change.line.unwrap();
    let rollback = r#"{"type":"goal","from":"a","state":"done"}"#;
    let rebuilt = fold(&format!("{old}\n{event}\n{rollback}"));
    assert!(rebuilt.skipped.is_empty());
    assert_eq!(rebuilt.goals["a"].state, GoalState::Done);
    assert_eq!(rebuilt.goals[&personal::key("g-1")], opened);
}

#[test]
fn silence_is_display_only_and_needs_a_known_old_timestamp() {
    let file = r#"{"type":"goal","from":"a","text":"old","at":"1970-01-01T00:00:00Z"}"#;
    let channel = fold(file);
    let goal = &channel.goals["a"];
    let day = super::super::HOLD_MS;
    assert!(!personal::silent(goal, day - 1));
    assert!(personal::silent(goal, day));
    assert_eq!(goal.state, GoalState::Active);
    assert!(!personal::silent(&Goal::default(), day));
    assert!(!personal::silent(&Goal { state: GoalState::Done, ..goal.clone() }, day));
}


#[test]
fn the_since_time_of_a_reopened_personal_goal_is_the_new_start() {
    let closed = Goal { from: "a".into(), text: "ship".into(), state: GoalState::Done,
        at: Some("two".into()), since: Some("one".into()), ..Goal::default() };
    let reopen = GoalLine { at: Some("three".into()), ..line(None, Some(GoalState::Active)) };
    assert_eq!(next_personal_goal(Some(&closed), reopen).unwrap().since.as_deref(), Some("three"));
}

#[test]
fn a_hand_written_line_without_text_reaches_the_only_open_goal() {
    let set = personal::decide(&fold(""), line(Some("ship"), None), None, Some("chat"), "m-1");
    let event = set.line.unwrap();
    let by_hand = r#"{"type":"goal","from":"a","state":"blocked","note":"no access"}"#;
    let channel = fold(&format!("{event}\n{by_hand}"));
    assert!(channel.skipped.is_empty());
    let goal = &channel.goals[&personal::key("g-1")];
    assert_eq!(goal.state, GoalState::Blocked);
    assert_eq!(goal.note.as_deref(), Some("no access"));
    assert_eq!((goal.id.as_deref(), goal.mark.as_deref()), (Some("g-1"), Some("chat")));
    assert_eq!(channel.goals.len(), 1);
}

#[test]
fn a_hand_written_line_is_not_guessed_between_two_open_goals() {
    let first = personal::decide(&fold(""), line(Some("one"), None), None, Some("x"), "m-1").line.unwrap();
    let second = personal::decide(&fold(&first), line(Some("two"), None), None, Some("y"), "m-2").line.unwrap();
    let by_hand = r#"{"type":"goal","from":"a","state":"done"}"#;
    let channel = fold(&format!("{first}\n{second}\n{by_hand}"));
    assert!(channel.goals.values().all(|goal| goal.state == GoalState::Active));
}
