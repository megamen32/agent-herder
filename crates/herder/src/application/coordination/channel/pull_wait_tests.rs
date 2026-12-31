use super::*;
use crate::application::coordination::channel::{
    decide_task, fold, render_entry, standing, Clock, Entry, Standing,
};
use serde_json::json;

const PR: &str = "https://github.com/megamen32/agent-herder/pull/42";
const BASE: &str = r#"{"type":"task","id":"a","text":"do the live check","from":"planner","state":"open","size":"S","due":"2027-01-06","until":"PR https://github.com/megamen32/agent-herder/pull/42 is merged and rolled out on server-100"}"#;
const AT: &str = "2026-12-31T12:00:00Z";
const NOW: i64 = 1_798_718_400_000;

#[test]
fn detect_delivery_and_dependency_without_taking_over_other_conditions() {
    assert_eq!(
        delivery(&format!("Shipped.\n{PR}\nCI note")).unwrap().url,
        PR
    );
    assert!(delivery(&format!("See also {PR}")).is_none());
    for (condition, expected) in [
        (format!("{PR} merged and rolled out"), Some((PR, true))),
        (format!("{PR} is merged"), Some((PR, false))),
        (
            "the release with PR #42 is live on server-100".into(),
            Some((PR, true)),
        ),
        ("https://github.com/a/b/pull/42 is deployed".into(), None),
        (
            format!("{PR} merged and https://github.com/a/b/pull/2 merged"),
            None,
        ),
        (format!("the author explains the decision in {PR}"), None),
    ] {
        assert_eq!(
            dependency(&condition)
                .as_ref()
                .map(|w| (w.url.as_str(), w.rollout)),
            expected
        );
    }
    for (status, note, expected) in [
        (
            "blocked",
            format!("Not finished by the strongest models (run 3 of 3): posted {PR}"),
            true,
        ),
        ("blocked", "Failed to get permission to work".into(), false),
        ("open", format!("PR checks failed: {PR}. Repair it."), false),
        ("done", format!("PR merged: {PR}"), false),
    ] {
        let c = fold(&json!({"type":"task","id":"a","from":"agent","text":"do it","state":status,"note":note}).to_string());
        assert_eq!(current(&c.tasks["a"]).is_some(), expected, "{status}");
    }
}

#[test]
fn github_readings_report_the_actual_wait_and_repair_bad_prs() {
    let wait = delivery(PR).unwrap();
    let facts = |conflict, passed, pending: Vec<&str>, failed: Vec<&str>, draft, state| {
        json!({
            "state": state, "conflict": conflict, "draft": draft,
            "checks": {"passed": passed, "pending": pending, "failed": failed}
        })
    };
    for (fact, live, expected) in [
        (
            facts(false, 0, vec!["ci"], vec![], false, "OPEN"),
            false,
            Reading::Waiting(Stage::Checks),
        ),
        (
            facts(false, 1, vec![], vec![], true, "OPEN"),
            false,
            Reading::Waiting(Stage::Review),
        ),
        (
            facts(false, 1, vec![], vec![], false, "OPEN"),
            false,
            Reading::Waiting(Stage::Merge),
        ),
        (
            facts(false, 1, vec!["runner"], vec!["test"], false, "OPEN"),
            false,
            Reading::Repair("PR checks failed"),
        ),
        (
            facts(true, 1, vec![], vec![], false, "OPEN"),
            false,
            Reading::Repair("The PR has a merge conflict"),
        ),
        (
            json!({"state":"CLOSED"}),
            false,
            Reading::Repair("The PR was closed without merging"),
        ),
        (
            json!({"state":"MERGED"}),
            false,
            Reading::Waiting(Stage::Rollout),
        ),
        (json!({"state":"MERGED"}), true, Reading::Merged),
    ] {
        assert_eq!(reading(&fact, live, &wait), Some(expected));
    }
    assert_eq!(reading(&Value::Null, false, &wait), None);
    let merge_only = dependency(&format!("{PR} is merged")).unwrap();
    assert_eq!(
        reading(&json!({"state":"MERGED"}), false, &merge_only),
        Some(Reading::Merged)
    );
}

#[test]
fn merge_event_clears_a_future_date_and_makes_the_item_startable() {
    let clock = Clock {
        now_ms: NOW,
        at: AT,
        new_id: "pull",
    };
    let c = fold(BASE);
    let t = &c.tasks["a"];
    assert_eq!(t.deferred_by.as_deref(), Some("planner"));
    assert_eq!(standing(&c, t, NOW), Standing::Pull);
    let stale_take = TaskLine {
        id: "a".into(),
        goal: GoalLine {
            from: "herder-hands-r1".into(),
            state: Some(GoalState::Active),
            ..GoalLine::default()
        },
        ..TaskLine::default()
    };
    assert!(decide_task(&c, "agent-herder", stale_take, &clock)
        .unwrap()
        .held_by
        .is_some());
    let wait = current(t).unwrap();
    let edit = update(t, wait, Reading::Waiting(Stage::Merge), None).unwrap();
    let data = decide_task(&c, "agent-herder", edit, &clock)
        .unwrap()
        .line
        .unwrap();
    let persisted = format!("{BASE}\n{data}");
    let c = fold(&persisted);
    let t = &c.tasks["a"];
    assert_eq!(t.deferred_by.as_deref(), Some("planner"));
    let wait = current(t).unwrap();
    assert_eq!(wait.stage, Stage::Merge);
    assert!(update(t, wait.clone(), Reading::Waiting(Stage::Merge), None).is_none());
    let red = json!({"state":"OPEN","checks":{"failed":["ci"]}});
    let read = reading(&red, false, &wait).unwrap();
    assert_eq!(read, Reading::Waiting(Stage::Repair));
    let edit = update(t, wait, read, None).unwrap();
    let data = decide_task(&c, "agent-herder", edit, &clock).unwrap().line.unwrap();
    let persisted = format!("{persisted}\n{data}");
    let c = fold(&persisted);
    let t = &c.tasks["a"];
    assert_eq!(standing(&c, t, NOW), Standing::Pull);
    assert_eq!(t.due.as_deref(), Some("2027-01-06"));
    assert_eq!(t.deferred_by.as_deref(), Some("planner"));
    let wait = current(t).unwrap();
    let edit = update(t, wait, Reading::Merged, None).unwrap();
    let data = decide_task(&c, "agent-herder", edit, &clock)
        .unwrap()
        .line
        .unwrap();
    let c = fold(&format!("{persisted}\n{data}"));
    let t = &c.tasks["a"];
    assert_eq!(standing(&c, t, NOW), Standing::Free);
    assert!(t.until.is_none() && t.due.is_none() && t.deferred_by.is_none());
    assert!(t.goal.note.as_deref().unwrap().contains(PR));
}

#[test]
fn a_delivered_pr_stays_open_until_merge_and_returns_to_work_if_it_goes_red() {
    let line = TaskLine {
        id: "a".into(),
        pull_wait: delivery(PR),
        goal: GoalLine {
            from: "herder".into(),
            text: Some("do".into()),
            note: Some("worker proof".into()),
            state: Some(GoalState::Open),
            ..GoalLine::default()
        },
        ..TaskLine::default()
    };
    let c = fold(&render_entry(&Entry::Task(line)));
    let t = &c.tasks["a"];
    let wait = current(t).unwrap();
    for (read, expected) in [
        (Reading::Merged, GoalState::Done),
        (Reading::Repair("PR checks failed"), GoalState::Open),
    ] {
        let edit = update(t, wait.clone(), read, None).unwrap();
        assert_eq!(edit.goal.state, Some(expected));
        assert!(edit.goal.note.unwrap().contains("worker proof"));
    }
}

#[test]
fn deferral_attribution_survives_an_assignee_change_and_decodes_older_lines() {
    for (me, remind, expected) in [
        ("agent", false, "agent"),
        ("herder-hands-r1", false, "herder"),
        ("agent", true, "owner"),
    ] {
        let one = json!({"type":"task","id":"a","text":"do","from":me,"due":"2027-01-06","remind":remind});
        let two = json!({"type":"task","id":"a","from":"another","assignee":"worker"});
        let c = fold(&format!("{one}\n{two}"));
        assert_eq!(c.tasks["a"].deferred_by.as_deref(), Some(expected));
    }
}

#[test]
fn the_draft_compile_wait_is_display_only_while_the_workflow_owns_it() {
    let c = fold(
        &json!({"type":"task","id":"a","text":"do it","from":"agent","state":"open",
        "due":"2027-01-06","note":format!("GitHub compiles its draft PR: worker proof\n{PR}")})
        .to_string(),
    );
    let t = &c.tasks["a"];
    assert_eq!(draft_check(t, NOW).unwrap().stage, Stage::Checks);
    assert!(draft_check(t, NOW + 14 * 86_400_000).is_none());
    assert!(current(t).is_none());
}
