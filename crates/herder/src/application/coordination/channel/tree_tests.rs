use super::*;
use crate::application::coordination::channel::Standing;
use crate::application::coordination::channel::{fold, gains, offers};

const ROOT: &str = r#"{"type":"task","id":"g","level":"goal","from":"a","text":"Grow","gain":"owner","at":"2026-01-01"}
"#;

#[test]
fn planner_claim_rechecks_the_topic_under_lock() {
    use super::super::{Clock, decide_task};
    let c = fold(&format!("{ROOT}{}", r#"{"type":"task","id":"other","text":"other","level":"direction","from":"herder-hands-first","state":"active"}"#));
    let line = serde_json::from_str(r#"{"id":"g","from":"herder-hands-second","state":"active"}"#).unwrap();
    let clock = Clock { now_ms: 0, at: "1970-01-01", new_id: "take" };
    let claim = decide_task(&c, "p", line, &clock).unwrap();
    assert_eq!(claim.held_by.as_deref(), Some("herder-hands-first"));
    assert!(claim.line.is_none());
}

#[test]
fn planner_changes_approach_after_three_flat_decisions() {
    let mut file = ROOT.to_owned() + "{\"type\":\"task\",\"id\":\"g\",\"from\":\"a\",\"measure\":{\"now\":\"2\"}}\n";
    for n in 1..=3 {
        file += &format!("{{\"type\":\"task\",\"id\":\"g\",\"from\":\"a\",\"note\":\"choice {n}\"}}\n");
        let c = fold(&file);
        assert_eq!(super::super::planner::prompt(&c, "p", &c.tasks["g"], 0).contains("Three decisions"), n == 3);
    }
    let c = fold(&(file + r#"{"type":"task","id":"g","from":"a","measure":{"now":"3"}}"#));
    assert!(c.unchanged.is_empty());
}

#[test]
fn planner_leaves_active_branches_alone_but_put_off_children_ask_for_a_decision() {
    let c = fold(&format!("{ROOT}{}", r#"{"type":"task","id":"x","parent":"g","text":"later","from":"a","due":"2026-02-01"}"#));
    assert_eq!(need(&c, &c.tasks["g"], parse_due("2026-01-10").unwrap()), Need::Decide { reason: ALL_PUT_OFF });
    let c = fold(&format!("{ROOT}{}", r#"{"type":"task","id":"g","from":"herder-hands-1","state":"active"}"#));
    assert_eq!(need(&c, &c.tasks["g"], parse_due("2026-01-10").unwrap()), Need::Moving);
}

#[test]
fn only_put_off_items_under_a_direction() {
    let child = |extra: &str| {
        format!("{ROOT}{{\"type\":\"task\",\"id\":\"x\",\"parent\":\"g\",\"text\":\"later\",\"from\":\"a\",\"due\":\"2026-02-01\",\"at\":\"2026-01-02\"{extra}}}\n")
    };
    let decided = |at: &str| format!("{{\"type\":\"task\",\"id\":\"g\",\"from\":\"a\",\"note\":\"wait for it\",\"at\":\"{at}\"}}\n");
    let moving = "{\"type\":\"task\",\"id\":\"y\",\"parent\":\"g\",\"text\":\"now\",\"from\":\"a\",\"at\":\"2026-01-09\"}\n";
    let now = parse_due("2026-01-09").unwrap();
    let cases = [
        ("only a put-off child under it", child(""), Need::Decide { reason: ALL_PUT_OFF }),
        ("decided after the child changed", child("") + &decided("2026-01-09"), Need::Moving),
        ("decided before the child changed", child("") + &decided("2026-01-01"), Need::Decide { reason: ALL_PUT_OFF }),
        ("another open item moves", child("") + moving, Need::Moving),
    ];
    for (name, file, want) in cases {
        let c = fold(&file);
        assert_eq!(need(&c, &c.tasks["g"], now), want, "{name}");
    }
}

#[test]
fn the_planner_asks_for_the_decision_in_russian_first() {
    let c = fold(ROOT);
    let text = super::super::planner::prompt(&c, "p", &c.tasks["g"], 0);
    assert!(text.contains("one plain Russian sentence for the owner"), "{text}");
    assert!(text.contains("after a line break, in English"), "{text}");
}

#[test]
fn decisions_follow_changes_below() {
    let assess = |file: &str, now| {
        let c = fold(file);
        need(&c, &c.tasks["g"], now)
    };
    let now = parse_due("2026-01-02").unwrap();
    assert!(matches!(assess(ROOT, now), Need::Decide { .. }));
    for state in ["done", "blocked", "open"] {
        let file = format!("{ROOT}{{\"type\":\"task\",\"id\":\"x\",\"parent\":\"G\",\"text\":\"x\",\"from\":\"a\",\"state\":\"{state}\",\"at\":\"2026-01-02\"}}\n");
        assert_eq!(assess(&file, now) == Need::Moving, state != "done");
        assert_eq!(matches!(assess(&file, now + QUIET_MS), Need::Decide { .. }), state != "blocked");
        let decided = file + r#"{"type":"task","id":"g","from":"a","note":"decided","at":"2026-01-03"}
"#;
        assert_eq!(assess(&decided, now + QUIET_MS), Need::Moving);
        let more = decided + r#"{"type":"task","id":"y","from":"a","text":"next","parent":"g","at":"2026-01-04"}"#;
        assert_eq!(assess(&more, now + 2 * QUIET_MS), Need::Moving);
    }
}

#[test]
fn nested_decision_and_invalid_links() {
    let c = fold(&format!("{ROOT}{}", r#"{"type":"task","id":"d","from":"a","text":"Reach","parent":"g","level":"direction"}
{"type":"task","id":"x","from":"a","text":"try","parent":"d","state":"blocked"}
{"type":"task","id":"a","from":"a","text":"a","parent":"b"}
{"type":"task","id":"b","from":"a","text":"b","parent":"a"}
{"type":"task","id":"z","from":"a","text":"z","parent":"missing"}"#));
    assert_eq!(need(&c, &c.tasks["g"], 0), Need::Moving);
    assert_eq!(need(&c, &c.tasks["d"], 0), Need::Moving, "its blocked child already has a handler");
    assert_eq!(gains(&c)["x"], Gain::Owner);
    assert_eq!(purpose(&c, &c.tasks["x"]).unwrap(), "What it is for: Grow > Reach");
    assert_eq!(offers(&c, "m", 0).len(), 3);
    assert!(hint(&c, &c.tasks["a"]).unwrap().contains("circle"));
    assert!(hint(&c, &c.tasks["z"]).unwrap().contains("missing"));
}

const DAY: i64 = 24 * 60 * 60 * 1000;

fn put_off_until(extra: &str) -> String {
    format!(
        "{ROOT}{{\"type\":\"task\",\"id\":\"x\",\"parent\":\"g\",\"text\":\"Run more workers\",\"from\":\"a\",\"until\":\"when there are more limits\",\"note\":\"limits are short now\",\"at\":\"2026-01-01\"{extra}}}\n"
    )
}

#[test]
fn a_condition_in_words_is_not_started_and_comes_up_after_a_week_once() {
    use super::super::deferred::standing;
    let start = parse_due("2026-01-01").unwrap();
    let c = fold(&put_off_until(""));
    let x = &c.tasks["x"];
    assert_eq!(x.until.as_deref(), Some("when there are more limits"));
    let soon = start + 7 * DAY - 1;
    assert_eq!(standing(&c, x, soon), Standing::Later);
    assert!(offers(&c, "a", soon).is_empty(), "nobody is offered it");
    assert_eq!(need(&c, &c.tasks["g"], soon), Need::Decide { reason: ALL_PUT_OFF }, "put-off work moves nothing: the branch needs a decision");
    assert_eq!(standing(&c, x, start + 7 * DAY), Standing::Decide, "its planner looks at it");
    assert!(offers(&c, "a", start + 8 * DAY).is_empty(), "still not handed out as work");
    // The planner puts it off again with a fresh reason: the next look is a week later.
    let again = fold(&(put_off_until("") + r#"{"type":"task","id":"x","from":"herder-hands-1","note":"still short","at":"2026-01-08"}"#));
    let x = &again.tasks["x"];
    assert_eq!(standing(&again, x, start + 8 * DAY), Standing::Later);
    assert_eq!(standing(&again, x, start + 14 * DAY), Standing::Decide);
    // Started: the condition is cleared and anyone may take it.
    let started = fold(&(put_off_until("") + r#"{"type":"task","id":"x","from":"herder-hands-1","until":"","at":"2026-01-08"}"#));
    assert_eq!(started.tasks["x"].until, None);
    assert_eq!(standing(&started, &started.tasks["x"], start + 8 * DAY), Standing::Free);
}

#[test]
fn a_condition_with_a_date_comes_up_on_that_date() {
    use super::super::deferred::standing;
    let c = fold(&put_off_until(",\"due\":\"2026-01-03\""));
    let x = &c.tasks["x"];
    assert_eq!(standing(&c, x, parse_due("2026-01-03").unwrap() - 1), Standing::Later);
    assert_eq!(standing(&c, x, parse_due("2026-01-03").unwrap()), Standing::Decide);
    // A date older than the last change does not bring it back at once.
    let redone = fold(&(put_off_until(",\"due\":\"2026-01-03\"") + r#"{"type":"task","id":"x","from":"p","note":"not yet","at":"2026-01-04"}"#));
    assert_eq!(standing(&redone, &redone.tasks["x"], parse_due("2026-01-05").unwrap()), Standing::Later);
}

#[test]
fn a_branch_put_off_with_a_condition_is_later_until_its_look() {
    let file = r#"{"type":"task","id":"g","level":"goal","from":"a","text":"Grow","until":"after the move","at":"2026-01-01"}
"#;
    let c = fold(file);
    let start = parse_due("2026-01-01").unwrap();
    assert_eq!(need(&c, &c.tasks["g"], start + 6 * DAY), Need::Later);
    assert_eq!(need(&c, &c.tasks["g"], start + 7 * DAY), Need::Decide { reason: CONDITION });
}

#[test]
fn a_dated_direction_needs_one_review_even_while_its_child_moves() {
    use super::super::deferred::standing;
    let file = r#"{"type":"task","id":"d","level":"direction","from":"a","text":"Grow","due":"2026-01-02","at":"2026-01-01T22:00:00Z"}
{"type":"task","id":"x","parent":"d","from":"a","text":"Work","state":"active","at":"2026-01-01T23:00:00Z"}
"#;
    let due = parse_due("2026-01-02").unwrap();
    let c = fold(file);
    assert_eq!(need(&c, &c.tasks["d"], due - 1), Need::Later);
    assert_eq!(standing(&c, &c.tasks["d"], due - 1), Standing::Later);
    assert_eq!(need(&c, &c.tasks["d"], due), Need::Decide { reason: DATE });
    let reviewed = fold(&(file.to_owned() + r#"{"type":"task","id":"d","from":"p","note":"continue","at":"2026-01-02"}"#));
    assert_eq!(need(&reviewed, &reviewed.tasks["d"], due + 1), Need::Moving);
}

#[test]
fn the_planner_prompt_names_the_condition() {
    use super::super::planner::prompt;
    let c = fold(&put_off_until(""));
    let now = parse_due("2026-01-09").unwrap();
    let own = prompt(&c, "p", &c.tasks["x"], now);
    assert!(own.contains("when there are more limits") && own.contains("limits are short now"), "{own}");
    assert!(own.contains("ask the owner"), "{own}");
    for evidence in [
        "git --literal-pathspecs log -1 --follow",
        "status --porcelain",
        "a real edit event identifies the session",
        "the local editor is unknown",
    ] {
        assert!(own.contains(evidence), "{own}");
    }
    let branch = prompt(&c, "p", &c.tasks["g"], now);
    assert!(branch.contains("Put off x") && branch.contains("until: when there are more limits"), "{branch}");
}

#[test]
fn a_newcomer_learns_the_goal_and_its_direction_in_two_lines() {
    let dirs = r#"{"type":"task","id":"d1","parent":"g","level":"direction","text":"Faster","from":"a"}
{"type":"task","id":"d2","parent":"g","level":"direction","text":"Cheaper","from":"a"}
{"type":"task","id":"w","parent":"d2","text":"cut","from":"a","assignee":"b","state":"active"}
"#;
    let c = fold(&format!("{ROOT}{dirs}"));
    let mine = orientation(&c, "b").unwrap();
    assert_eq!(mine.lines().count(), 2, "{mine}");
    assert!(mine.contains("g: Grow") && mine.contains("d2: Cheaper") && !mine.contains("d1"), "{mine}");
    let other = orientation(&c, "z").unwrap();
    assert_eq!(other.lines().count(), 2, "{other}");
    assert!(other.contains("d1") && other.contains("d2"), "{other}");
    let plain = fold("{\"type\":\"task\",\"id\":\"t\",\"text\":\"x\",\"from\":\"a\"}\n");
    assert_eq!(orientation(&plain, "b"), None, "no tree, nothing to say");
}
