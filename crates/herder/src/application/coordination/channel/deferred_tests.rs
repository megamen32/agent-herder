use super::super::goal::GoalLine;
use super::super::task::TaskLine;
use super::super::{decide_task, fold};
use super::*;

const HOUR: i64 = 60 * 60 * 1000;
const DUE: &str = "2026-12-25T09:00:00+03:00";

fn at(offset_ms: i64) -> i64 {
    parse_due(DUE).unwrap() + offset_ms
}

fn stamp(now_ms: i64) -> String {
    DateTime::from_timestamp_millis(now_ms).unwrap().to_rfc3339()
}

/// One step of a file: the change of a shared item at a moment.
fn step(file: &str, now_ms: i64, line: TaskLine) -> String {
    let at = stamp(now_ms);
    let clock = Clock { now_ms, at: &at, new_id: "m" };
    let mut line = line;
    line.goal.at = Some(at.clone());
    let decided = decide_task(&fold(file), "t", line, &clock).unwrap();
    format!("{file}{}\n", decided.line.unwrap_or_default())
}

fn remind(file: &str, now_ms: i64) -> (String, usize) {
    let at = stamp(now_ms);
    let lines = due_lines(&fold(file), "t", &Clock { now_ms, at: &at, new_id: "m" });
    let added: String = lines.iter().map(|line| format!("{line}\n")).collect();
    (format!("{file}{added}"), lines.len())
}

fn line(from: &str, id: &str, state: Option<GoalState>) -> TaskLine {
    TaskLine {
        id: id.into(),
        goal: GoalLine { from: from.into(), state, ..GoalLine::default() },
        ..TaskLine::default()
    }
}

fn put_off(from: &str) -> TaskLine {
    TaskLine {
        due: Some(DUE.into()),
        goal: GoalLine { text: Some("rotate the keys".into()), ..line(from, "", Some(GoalState::Open)).goal },
        id: "keys".into(),
        ..TaskLine::default()
    }
}

fn now_standing(file: &str, now_ms: i64) -> Standing {
    let channel = fold(file);
    standing(&channel, &channel.tasks["keys"], now_ms)
}

const DOT: &str = "{\"type\":\"join\",\"from\":\"dot\",\"areas\":[\"*\"]}\n";

#[test]
fn a_due_time_is_a_moment_or_a_day() {
    assert_eq!(parse_due("2026-12-25T00:00:00Z"), parse_due(" 2026-12-25 "));
    for wrong in ["tomorrow", "", "2026-13-01", "25.12.2026"] {
        assert_eq!(parse_due(wrong), None, "{wrong}");
    }
}

#[test]
fn work_put_off_wakes_its_author_first_and_then_is_free() {
    let file = step(DOT, at(-20 * HOUR), put_off("author"));
    assert!(fold(&file).posts.is_empty(), "nobody is asked before the time");
    assert_eq!(now_standing(&file, at(-1)), Standing::Later);
    assert_eq!(remind(&file, at(-1)).1, 0);

    let (file, written) = remind(&file, at(0));
    assert_eq!((written, now_standing(&file, at(0))), (1, Standing::Asked));
    let channel = fold(&file);
    assert_eq!(channel.posts[0].to, ["author"]);
    for part in ["rotate the keys", "\"id\":\"keys\"", "\"due\"", "\"state\":\"active\""] {
        assert!(channel.posts[0].text.contains(part), "{part}");
    }
    assert_eq!(remind(&file, at(1)).1, 0, "asked once");
    assert!(offers(&channel, "other", at(1)).is_empty());
    assert_eq!(offers(&channel, "author", at(1)).len(), 1);

    let (file, written) = remind(&file, at(HOUR));
    assert_eq!((written, now_standing(&file, at(HOUR))), (1, Standing::Free));
    assert_eq!(fold(&file).posts[1].to, ["dot"]);
    assert_eq!(remind(&file, at(2 * HOUR)).1, 0);
    assert_eq!(offers(&fold(&file), "other", at(HOUR)).len(), 1);
}

#[test]
fn agent_advisory_date_keeps_a_mailed_member_reserved() {
    let mut advisory = put_off("author");
    advisory.due_by = Some(super::super::DueBy::AgentAdvisory);
    let file = step("", at(-HOUR), advisory);
    assert_eq!(now_standing(&file, at(-HOUR)), Standing::Free, "advisory dates do not delay hand-out");

    let claimed = step(&file, at(-HOUR), line("herder-hands-run-1", "keys", Some(GoalState::Active)));
    let transfer = TaskLine {
        assignee: Some("member".into()),
        ..line("member", "keys", Some(GoalState::Open))
    };
    let file = step(&claimed, at(0), transfer);
    let channel = fold(&file);
    assert_eq!(channel.tasks["keys"].due_by, Some(super::super::DueBy::AgentAdvisory));
    assert!(channel.tasks["keys"].member_reservation);

    assert_eq!(standing(&channel, &channel.tasks["keys"], at(2 * HOUR)), Standing::Asked);
    assert!(offers(&channel, "other", at(2 * HOUR)).is_empty());
    assert_eq!(offers(&channel, "member", at(2 * HOUR)).len(), 1);
    assert_eq!(standing(&channel, &channel.tasks["keys"], at(HOLD_MS)), Standing::Free);
    assert_eq!(offers(&channel, "other", at(HOLD_MS)).len(), 1, "an expired reservation frees the task");
}

#[test]
fn putting_off_again_moves_the_time_and_asks_the_one_who_did_it() {
    let file = step(DOT, at(-HOUR), put_off("author"));
    let (file, _) = remind(&file, at(0));
    let mut later = line("helper", "keys", Some(GoalState::Open));
    later.due = Some("2026-12-26".into());
    let file = step(&file, at(1), later);
    assert_eq!(now_standing(&file, at(HOUR)), Standing::Later);
    let (file, written) = remind(&file, at(48 * HOUR) - 38 * HOUR + 28 * HOUR);
    assert_eq!(written, 1);
    assert_eq!(fold(&file).posts[1].to, ["dot"], "helper had a day to answer");
}

#[test]
fn a_holder_that_went_silent_loses_the_item_and_an_active_one_does_not() {
    let file = step("", at(-HOUR), put_off("author"));
    let file = step(&file, at(0), line("a", "keys", Some(GoalState::Active)));
    assert_eq!(now_standing(&file, at(HOLD_MS - 1)), Standing::Held);
    assert!(busy(&fold(&file), "a", at(1)) && !busy(&fold(&file), "b", at(1)));
    let mut step_done = line("a", "keys", None);
    step_done.goal.note = Some("half".into());
    let alive = step(&file, at(HOLD_MS - 1), step_done);
    assert_eq!(now_standing(&alive, at(HOLD_MS)), Standing::Held);

    let early = step(&file, at(HOUR), line("b", "keys", Some(GoalState::Active)));
    assert_eq!(fold(&early).tasks["keys"].assignee.as_deref(), Some("a"));
    let taken = step(&file, at(HOLD_MS), line("b", "keys", Some(GoalState::Active)));
    assert_eq!(fold(&taken).tasks["keys"].assignee.as_deref(), Some("b"));
    assert_eq!(remind(&file, at(HOLD_MS)).1, 0, "taken work has no due letter");
}

#[test]
fn what_waits_for_the_owner_or_is_closed_is_offered_to_nobody() {
    for patch in [r#""needsOwner":true"#, r#""state":"blocked""#, r#""state":"done""#] {
        let file = format!(r#"{{"type":"task","id":"keys","from":"a","text":"x",{patch}}}"#);
        assert!(offers(&fold(&file), "b", at(0)).is_empty(), "{patch}");
    }
}

#[test]
fn own_and_overdue_items_come_first() {
    let task = |id: &str, more: &str| format!("{{\"type\":\"task\",\"id\":\"{id}\",\"from\":\"a\",\"text\":\"x\"{more}}}\n");
    let file = [
        task("old", ",\"at\":\"2026-01-01T00:00:00Z\""),
        task("less", ",\"due\":\"2026-12-20\""),
        task("more", ",\"due\":\"2026-12-01\""),
        task("mine", ",\"assignee\":\"me\",\"at\":\"2026-12-01T00:00:00Z\""),
    ]
    .concat();
    let channel = fold(&file);
    let ids: Vec<&str> = offers(&channel, "me", at(0)).iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["mine", "more", "less", "old"]);
}

#[test]
fn an_item_put_off_for_somebody_else_is_quiet_until_it_is_due() {
    let mut other = put_off("author");
    other.assignee = Some("dot".into());
    let file = step(DOT, at(-HOUR), other);
    assert!(fold(&file).posts.is_empty());
    let (file, _) = remind(&file, at(0));
    assert_eq!(fold(&file).posts[0].to, ["dot"]);
}

#[test]
fn a_holder_that_says_it_again_keeps_the_item() {
    let active = || line("a", "keys", Some(GoalState::Active));
    let file = step("", at(-HOUR), put_off("author"));
    let file = step(&file, at(0), active());
    assert_eq!(step(&file, at(1), active()), format!("{file}\n"), "a retry writes nothing");
    let again = step(&file, at(HOLD_MS), active());
    assert_eq!(now_standing(&again, at(HOLD_MS)), Standing::Held);
}
