use super::super::task::TaskDecision;
use super::super::{Clock, Standing, decide_task, due_lines, fold, parse_due, standing};
use super::super::owner_ask::Choice;
use super::*;

const NOON: &str = "2026-12-30T12:00:00Z";

fn ms(at: &str) -> i64 {
    parse_due(at).unwrap()
}

fn by(from: &str) -> TaskLine {
    TaskLine { id: "x".into(), goal: GoalLine { from: from.into(), ..GoalLine::default() }, ..TaskLine::default() }
}

fn change(file: &mut String, line: TaskLine, at: &str) -> TaskDecision {
    let line = TaskLine { goal: GoalLine { at: Some(at.into()), ..line.goal }, ..line };
    let decision = decide_task(&fold(file), "p", line, &Clock { now_ms: ms(at), at, new_id: at }).unwrap();
    file.extend(decision.line.iter().map(|line| format!("{line}\n")));
    decision
}

fn put_off(line: TaskLine) -> TaskLine {
    TaskLine { goal: GoalLine { text: Some("Write to Mac".into()), state: Some(GoalState::Open), ..line.goal }, title: Some("Секретарь на Mac".into()), ..line }
}

fn round(file: &mut String, at: &str) -> usize {
    let lines = due_lines(&fold(file), "p", &Clock { now_ms: ms(at), at, new_id: at });
    file.extend(lines.iter().map(|line| format!("{line}\n")));
    lines.len()
}

#[test]
fn explicit_deferral_needs_a_future_date_in_the_same_change() {
    let own = |value: &str| Some(value.to_owned());
    let channel = fold("");
    let clock = Clock { now_ms: ms(NOON), at: NOON, new_id: NOON };
    for line in [
        TaskLine { until: own("more limits"), ..by("a") },
        TaskLine { remind: Some(true), ..by("a") },
        TaskLine { remind: Some(true), due: own("2026-12-01"), ..by("a") },
        TaskLine { until: own("more limits"), due: own(" "), ..by("a") },
    ] {
        assert_eq!(decide_task(&channel, "p", put_off(line), &clock).unwrap_err(), "due_required");
    }
    for (line, due) in [
        (TaskLine { until: own("more limits"), due: own("2027-02-01"), ..by("a") }, Some("2027-02-01")),
        (by("a"), None),
    ] {
        assert_eq!(change(&mut String::new(), put_off(line), NOON).task.due.as_deref(), due);
    }
}

#[test]
fn editing_the_note_does_not_move_the_date_and_clearing_it_requires_clearing_the_condition() {
    let mut file = String::new();
    let due = "2027-01-06";
    change(&mut file, put_off(TaskLine { until: Some("more limits".into()), due: Some(due.into()), ..by("a") }), NOON);
    let at = "2027-01-07T08:00:00Z";
    let mut note = by("a");
    note.goal.note = Some("still short".into());
    let task = change(&mut file, note, at).task;
    assert_eq!(task.due.as_deref(), Some(due));
    assert_eq!(standing(&fold(&file), &task, ms(at)), Standing::Decide);
    let clear = TaskLine { due: Some(String::new()), ..by("a") };
    let clock = Clock { now_ms: ms(at), at, new_id: at };
    assert_eq!(decide_task(&fold(&file), "p", clear.clone(), &clock).unwrap_err(), "due_required");
    let clear = TaskLine { until: Some(String::new()), ..clear };
    assert_eq!(change(&mut file, clear, at).task.due, None);
}

fn reminded() -> String {
    let mut file = String::new();
    change(&mut file, put_off(TaskLine { remind: Some(true), due: Some("2027-01-02".into()), size: Some(super::super::Size::M), ..by("lead") }), NOON);
    file
}

#[test]
fn on_its_day_the_owner_is_asked_once_and_nobody_starts_it() {
    let mut file = reminded();
    let stands = |file: &str, at: &str| { let c = fold(file); standing(&c, &c.tasks["x"], ms(at)) };
    assert_eq!(round(&mut file, "2027-01-01T00:00:00Z"), 0);
    assert_eq!(stands(&file, "2027-01-01T00:00:00Z"), Standing::Later);
    let day = "2027-01-02T09:00:00Z";
    assert_eq!(stands(&file, day), Standing::Waits, "before herder has asked");
    assert_eq!(round(&mut file, day), 1);
    let task = fold(&file).tasks["x"].clone();
    let ask = task.question.clone().unwrap();
    assert!(task.needs_owner && ask.text.contains("Секретарь на Mac"), "{ask:?}");
    assert_eq!((ask.by.as_str(), ask.options.len()), ("lead", 3));
    let letter = fold(&file).posts.last().unwrap().text.clone();
    assert!(letter.contains("put off") && !letter.contains("settle yourself"), "{letter}");
    assert_eq!(round(&mut file, "2027-01-02T09:01:00Z"), 0);
    assert_eq!(round(&mut file, "2027-01-20T09:01:00Z"), 0);
}

#[test]
fn every_answer_moves_it() {
    let at = "2027-01-02T10:00:00Z";
    for (answer, state, due, stands, letters) in [
        (NOW, GoalState::Open, None, Standing::Free, 1),
        (AGAIN, GoalState::Open, Some("2027-01-09T07:00:00Z"), Standing::Later, 0),
        ("в феврале", GoalState::Open, Some("2027-01-03T07:00:00Z"), Standing::Later, 1),
        (DROP, GoalState::Cancelled, Some("2027-01-02"), Standing::Closed, 0),
    ] {
        let mut file = reminded();
        round(&mut file, "2027-01-02T09:00:00Z");
        let before = fold(&file).posts.len();
        let choice = Some(Choice { answer: answer.into(), question: None });
        let task = change(&mut file, TaskLine { choice, ..by("owner") }, at).task;
        let channel = fold(&file);
        assert_eq!(channel.tasks["x"], task, "{answer}: the file alone says the same");
        assert_eq!((task.goal.state, task.due.as_deref(), task.needs_owner), (state, due, false), "{answer}");
        assert_eq!(standing(&channel, &task, ms(at)), stands, "{answer}");
        assert_eq!(channel.posts.len() - before, letters, "{answer}");
        assert!(task.goal.note.unwrap().contains(answer));
        // What was put off again is asked about again.
        let again = round(&mut file, "2027-01-10T09:00:00Z");
        assert_eq!(fold(&file).tasks["x"].needs_owner, due.is_some() && state == GoalState::Open, "{answer} {again}");
    }
}

#[test]
fn whoever_starts_it_ends_the_reminder() {
    let mut file = reminded();
    let mut line = by("lead");
    line.goal.state = Some(GoalState::Active);
    assert!(!change(&mut file, line, NOON).task.remind);
}
