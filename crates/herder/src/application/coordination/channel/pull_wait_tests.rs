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
        (
            "https://github.com/a/b/pull/42 is deployed".into(),
            Some(("https://github.com/a/b/pull/42", true)),
        ),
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
    let c = fold(BASE);
    let wait = current(&c.tasks["a"]).unwrap();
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
    let edit = update(&c, t, wait, Reading::Waiting(Stage::Merge), None).unwrap();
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
    assert!(update(&c, t, wait.clone(), Reading::Waiting(Stage::Merge), None).is_none());
    for read in [Reading::Merged, Reading::Repair("PR checks failed")] {
        let edit = update(&c, t, wait.clone(), read, None).unwrap();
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
        let edit = update(&c, t, wait.clone(), read, None).unwrap();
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

#[test]
fn december_replay_keeps_pushed_items_written_and_the_harness_change_unproved() {
    // PR observations saved from GitHub on 31.12, joined to shared-list item IDs
    // and their old states. Recreate only the evidence needed by the reducer.
    let rows: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/delivery-20261230-31.json"
    ))
    .unwrap();
    let mut counts = [0, 0];
    for row in rows {
        let topic = row["topic"].as_str().unwrap();
        let id = row["id"].as_str().unwrap();
        let url = row["url"].as_str().unwrap();
        let c = fold(
            &json!({"type":"task","id":id,"from":"coordinator","text":"historical handover",
            "state":row["old_state"],"note": if row["old_state"] == "open" {
                format!("Waits, nothing to do until then: PR #{}", row["number"])
            } else {
                format!("Worker report.\n{url}")
            },"at":AT})
            .to_string(),
        );
        let task = &c.tasks[id];
        let wait = historical(topic, task, super::super::parse_due(AT).unwrap()).unwrap();
        assert_eq!(wait.url, url);
        // The saved snapshot contains the open PRs' merge-state observations,
        // not a GitHub state field. This is a replay of the open backlog;
        // explicitly supply that synthetic fact, never infer it in the reducer.
        assert!(
            matches!(row["mergeStateStatus"].as_str(), Some("DIRTY" | "CLEAN" | "BLOCKED")),
            "{id}: unexpected snapshot merge state"
        );
        let facts = json!({"state":"OPEN","draft":row["isDraft"],"mergeState":row["mergeStateStatus"],
            "conflict":row["mergeStateStatus"] == "DIRTY","checks":{"failed":[],"pending":[],"passed":1}});
        let mut missing_state = facts.clone();
        missing_state.as_object_mut().unwrap().remove("state");
        assert!(reading(&missing_state, false, &wait).is_none(), "{id}: missing state must not imply delivery");
        let reading = reading(&facts, false, &wait).unwrap_or_else(|| panic!("{id}: open replay facts rejected"));
        let edit = update(&c, task, wait, reading, None).unwrap();
        let t = super::super::task::next_task(Some(task), edit).unwrap();
        assert_eq!(t.goal.state, GoalState::Open, "{id}");
        assert!(
            t.pull_wait.as_ref().unwrap().live_revision.is_none(),
            "{id}"
        );
        counts[usize::from(topic == "universal-userio")] += 1;
    }
    assert_eq!(counts, [40, 2]);

    // #2100 still had 189 guard exceptions. Even the stronger counterfactual
    // (merged and running) cannot close this owner item with just that report.
    let c = fold(
        r#"{"type":"task","id":"harness","from":"coord","gain":"owner","text":"Owner 31.12: «У нас что, до сих пор они все не идут через один интерфейс?»","note":"Guard exceptions reduced from 223 to 189."}"#,
    );
    let task = &c.tasks["harness"];
    let mut wait = delivery("https://github.com/megamen32/agent-herder/pull/2100").unwrap();
    wait.live_revision = Some("a".repeat(40));
    let live = update(&c, task, wait, Reading::Merged, None).unwrap();
    assert_eq!(live.goal.state, Some(GoalState::Open));
    assert_eq!(live.pull_wait.unwrap().stage, Stage::Live);
}

#[test]
fn ready_userio_revision_without_real_path_acceptance_is_live_not_proved() {
    let c = fold(r#"{"type":"task","id":"userio","from":"coord","gain":"owner","text":"Owner: «Deliver the actual working path»","note":"PR merged"}"#);
    let task = &c.tasks["userio"];
    let mut wait = delivery("https://github.com/megamen32/universal-userio/pull/42").unwrap();
    wait.live_revision = Some("b".repeat(40));
    let live = update(&c, task, wait.clone(), reading(&serde_json::json!({"state":"MERGED"}), true, &wait).unwrap(), None).unwrap();
    assert_eq!(live.goal.state, Some(GoalState::Open));
    let live_wait = live.pull_wait.unwrap();
    assert_eq!(live_wait.stage, Stage::Live);
    assert!(!super::super::delivery_review::proved(super::super::tree::gain(&c, task), Some(&live_wait), "Deployment ready"));
}

#[test]
fn a_reminder_or_unrelated_clause_is_not_an_automatic_pr_dependency() {
    let c = fold(&json!({"type":"task","id":"a","text":"do","from":"owner","due":"2027-01-06","remind":true,"until":format!("{PR} is merged")}).to_string());
    assert!(current(&c.tasks["a"]).is_none());
    assert!(dependency(&format!("{PR} is merged and credentials are issued")).is_none());
    assert!(dependency(&format!("{PR} is merged and rolled out on server-100")).is_some());
}

#[test]
fn reopening_a_done_item_does_not_inherit_the_previous_delivered_pr() {
    let one = json!({"type":"task","id":"a","from":"coord","text":"do","state":"done",
        "pullWait":{"url":PR,"stage":"live","start":false,"rollout":true,"liveRevision":"aaa"},
        "deliveryReview":{"status":"checked","covered":"old","missing":""}});
    let two = json!({"type":"task","id":"a","from":"coord","state":"open","note":"repair the result"});
    let c = fold(&format!("{one}\n{two}"));
    let task = &c.tasks["a"];
    assert!(task.pull_wait.is_none());
    assert!(task.delivery_review.is_none());
}

#[test]
fn editing_the_acceptance_criterion_requires_a_fresh_real_path_check() {
    let one = json!({"type":"task","id":"a","from":"coord","text":"do","state":"open",
        "gain":"owner","check":"old criterion","note":"Live check passed on aaa: old test",
        "pullWait":{"url":PR,"stage":"verify","start":false,"rollout":true,"liveRevision":"aaa"}});
    let two = json!({"type":"task","id":"a","from":"owner","check":"new criterion"});
    let c = fold(&format!("{one}\n{two}"));
    let task = &c.tasks["a"];
    assert_eq!(task.pull_wait.as_ref().unwrap().stage, Stage::Live);
    assert!(!task.goal.note.as_deref().unwrap_or("").contains("Live check passed on aaa:"));
}
