use super::*;
use crate::application::coordination::channel::{
    Clock, Entry, Standing, decide_task, fold, render_entry, standing,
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
        (String::new(), None),
        (
            format!("{PR} is merged and the owner approves the release"),
            None,
        ),
        (format!("{PR} is not merged"), None),
        (format!("{PR} is merged or someone approves"), None),
        (format!("{PR}/files is merged"), None),
        (
            "the release with PR #42 is live on server-100 and has approval".into(),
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
            false,
        ),
        (
            "blocked",
            format!("Already opened {PR}; waiting for an API key"),
            false,
        ),
        (
            "blocked",
            format!("Its draft PR does not pass (run 3 of 3); mark it ready after repair: {PR}"),
            false,
        ),
        ("blocked", "Failed to get permission to work".into(), false),
        ("open", format!("PR checks failed: {PR}. Repair it."), false),
        ("done", format!("PR merged: {PR}"), false),
    ] {
        let c = fold(&json!({"type":"task","id":"a","from":"agent","text":"do it","state":status,"note":note}).to_string());
        assert_eq!(current(&c.tasks["a"], NOW).is_some(), expected, "{status}");
    }
}

#[test]
fn a_saved_stage_cannot_take_over_a_compound_condition() {
    let condition = format!("{PR} is merged and the owner approves the release");
    let mut saved = dependency(&format!("{PR} is merged")).unwrap();
    saved.stage = Stage::Merge;
    let input = json!({
        "type":"task", "id":"a", "text":"wait for both", "from":"planner",
        "at":AT, "due":"2027-01-06", "until":condition, "pullWait":saved
    });
    let channel = fold(&input.to_string());
    let task = &channel.tasks["a"];
    assert_eq!(task.until.as_deref(), Some(condition.as_str()));
    assert!(task.pull_wait.is_some());
    assert!(current(task, NOW).is_none());
    assert_eq!(standing(&channel, task, NOW), Standing::Later);
    let due = super::super::parse_due("2027-01-06").unwrap();
    assert_eq!(standing(&channel, task, due), Standing::Decide);
}

#[test]
fn a_worker_pause_only_watches_a_complete_pr_condition() {
    let other = "https://github.com/o/r/pull/42";
    for (report, expected) in [
        (format!("{other} is merged"), Some((other, false))),
        (format!("{PR} is merged and rolled out"), Some((PR, true))),
        (
            format!("Waiting for {other} to be deployed and approved"),
            None,
        ),
        (format!("{other} is merged and approved"), None),
        (format!("{other} is deployed"), None),
        (other.to_owned(), None),
    ] {
        for have_saved_stage in [false, true] {
            let mut input = json!({
                "type":"task", "id":"a", "text":"wait for the actual condition", "from":"planner",
                "state":"open", "size":"S", "at":AT, "due":"2027-01-06", "assignee":"",
                "note":format!("Waits, nothing to do until then: {report}")
            });
            if have_saved_stage {
                // Older versions could cache a PR based on the link alone.
                let mut saved = PullWait::new(
                    if report.contains(PR) { PR } else { other }.into(),
                    true,
                    report.contains(PR),
                );
                saved.stage = Stage::Merge;
                input["pullWait"] = json!(saved);
            }
            let channel = fold(&input.to_string());
            let task = &channel.tasks["a"];
            let wait = current(task, NOW);
            assert_eq!(
                wait.as_ref().map(|w| (w.url.as_str(), w.rollout)),
                expected,
                "{report}; saved stage: {have_saved_stage}"
            );
            if let Some(wait) = wait {
                let stage = if have_saved_stage {
                    Stage::Merge
                } else {
                    Stage::Unknown
                };
                assert_eq!(wait.stage, stage);
                assert_eq!(standing(&channel, task, NOW), Standing::Pull);
            } else {
                assert_eq!(standing(&channel, task, NOW), Standing::Later);
            }
            let due = super::super::parse_due("2027-01-06").unwrap();
            assert!(current(task, due).is_none());
            assert_eq!(standing(&channel, task, due), Standing::Free);
        }
    }
}

#[test]
fn a_worker_pause_with_a_closed_pr_expires_on_its_retry_date() {
    // An ordinary dated pause asks its filer first unless explicitly released.
    // The PR wait must expire in both cases without overriding that rule.
    for (released, expected) in [(true, Standing::Free), (false, Standing::Asked)] {
        let mut input = json!({
            "type":"task", "id":"a", "text":"retry", "from":"planner", "state":"open",
            "size":"S", "due":"2027-01-06", "note":format!("Waits, nothing to do until then: {PR} is merged and rolled out")
        });
        if released {
            input["assignee"] = json!("");
        }
        let input = input.to_string();
        let c = fold(&input);
        let task = &c.tasks["a"];
        let wait = current(task, NOW).unwrap();
        let read = reading(&json!({"state":"CLOSED"}), false, &wait).unwrap();
        assert_eq!(read, Reading::Waiting(Stage::Repair));
        let clock = Clock {
            now_ms: NOW,
            at: AT,
            new_id: "stage",
        };
        let stage = update(task, wait, read, None, clock.at).unwrap();
        let line = decide_task(&c, "agent-herder", stage, &clock)
            .unwrap()
            .line
            .unwrap();
        let c = fold(&format!("{input}\n{line}"));
        let task = &c.tasks["a"];
        let due = super::super::parse_due("2027-01-06").unwrap();
        assert_eq!(standing(&c, task, due - 1), Standing::Pull);
        assert_eq!(standing(&c, task, due), expected);
        assert!(current(task, due).is_none());
        assert_eq!(
            standing(&c, task, due + super::super::deferred::ANSWER_MS),
            Standing::Free
        );
    }
}

#[test]
fn an_owner_word_suspends_a_branch_pull_wait_for_a_decision() {
    use super::super::tree::{self, Need};
    let legacy = json!({"type":"task","id":"p","text":"plan","from":"planner","level":"direction",
        "until":"https://github.com/o/r/pull/42 is merged"});
    // A legacy condition with no recorded time is already due for a review,
    // never an offer to start the dependent work.
    let c = fold(&legacy.to_string());
    assert_eq!(standing(&c, &c.tasks["p"], NOW), Standing::Decide);
    let mut branch = legacy;
    branch["at"] = json!(AT);
    branch["due"] = json!("2027-01-06");
    let branch = branch.to_string();
    let c = fold(&branch);
    let clock = Clock {
        now_ms: NOW,
        at: AT,
        new_id: "say",
    };
    assert_eq!(standing(&c, &c.tasks["p"], NOW), Standing::Pull);
    let edit = TaskLine {
        id: "p".into(),
        owner_said: Some("Change the plan".into()),
        goal: GoalLine {
            from: "owner".into(),
            ..GoalLine::default()
        },
        ..TaskLine::default()
    };
    let line = decide_task(&c, "agent-herder", edit, &clock)
        .unwrap()
        .line
        .unwrap();
    let c = fold(&format!("{branch}\n{line}"));
    let task = &c.tasks["p"];
    assert!(task.until.is_some());
    assert!(matches!(tree::need(&c, task, NOW), Need::Decide { .. }));
    assert_eq!(standing(&c, task, NOW), Standing::Decide);
    assert!(current(task, NOW).is_none());
}

#[test]
fn a_pr_completion_is_newer_than_the_last_branch_decision() {
    use super::super::tree::{self, Need};
    let input = format!(
        "{}\n{}",
        r#"{"type":"task","id":"p","text":"plan","from":"planner","level":"direction","at":"2026-12-31T09:00:00Z"}"#,
        json!({"type":"task","id":"a","text":"deliver","from":"planner","parent":"p",
               "at":"2026-12-31T08:00:00Z","pullWait":delivery(PR)})
    );
    let c = fold(&input);
    let task = &c.tasks["a"];
    let wait = current(task, NOW).unwrap();
    let clock = Clock {
        now_ms: NOW,
        at: AT,
        new_id: "merged",
    };
    assert_eq!(tree::need(&c, &c.tasks["p"], NOW), Need::Moving);
    assert!(
        update(
            task,
            wait.clone(),
            Reading::Waiting(Stage::Merge),
            None,
            clock.at
        )
        .unwrap()
        .goal
        .at
        .is_none()
    );
    let edit = update(task, wait, Reading::Merged, None, clock.at).unwrap();
    let line = decide_task(&c, "agent-herder", edit, &clock)
        .unwrap()
        .line
        .unwrap();
    let c = fold(&format!("{input}\n{line}"));
    assert_eq!(c.tasks["a"].goal.at.as_deref(), Some(AT));
    assert_eq!(c.tasks["a"].goal.state, GoalState::Done);
    assert!(matches!(
        tree::need(&c, &c.tasks["p"], NOW),
        Need::Decide { .. }
    ));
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
    assert!(
        decide_task(&c, "agent-herder", stale_take, &clock)
            .unwrap()
            .held_by
            .is_some()
    );
    let wait = current(t, NOW).unwrap();
    let edit = update(t, wait, Reading::Waiting(Stage::Merge), None, clock.at).unwrap();
    let data = decide_task(&c, "agent-herder", edit, &clock)
        .unwrap()
        .line
        .unwrap();
    let persisted = format!("{BASE}\n{data}");
    let c = fold(&persisted);
    let t = &c.tasks["a"];
    assert_eq!(t.deferred_by.as_deref(), Some("planner"));
    let wait = current(t, NOW).unwrap();
    assert_eq!(wait.stage, Stage::Merge);
    assert!(
        update(
            t,
            wait.clone(),
            Reading::Waiting(Stage::Merge),
            None,
            clock.at
        )
        .is_none()
    );
    let red = json!({"state":"OPEN","checks":{"failed":["ci"]}});
    let read = reading(&red, false, &wait).unwrap();
    assert_eq!(read, Reading::Waiting(Stage::Repair));
    let edit = update(t, wait, read, None, AT).unwrap();
    let data = decide_task(&c, "agent-herder", edit, &clock)
        .unwrap()
        .line
        .unwrap();
    let persisted = format!("{persisted}\n{data}");
    let c = fold(&persisted);
    let t = &c.tasks["a"];
    assert_eq!(standing(&c, t, NOW), Standing::Pull);
    assert_eq!(t.due.as_deref(), Some("2027-01-06"));
    assert_eq!(t.deferred_by.as_deref(), Some("planner"));
    let wait = current(t, NOW).unwrap();
    let edit = update(t, wait, Reading::Merged, None, clock.at).unwrap();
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
fn the_owner_reminder_takes_priority_over_saved_and_named_waits() {
    let at = "2027-01-06T00:00:00Z";
    let now = super::super::parse_due(at).unwrap();
    let clock = Clock {
        now_ms: now,
        at,
        new_id: "reminder",
    };
    let saved =
        json!({"type":"task","id":"a","text":"do","from":"planner","pullWait":delivery(PR)});
    for input in [saved.to_string(), BASE.to_owned()] {
        let input = format!(
            "{input}\n{}",
            json!({"type":"task","id":"a","from":"owner","due":"2027-01-06","remind":true})
        );
        let c = fold(&input);
        let task = &c.tasks["a"];
        assert!(task.remind);
        assert!(task.pull_wait.is_some() || task.until.is_some());
        assert_eq!(
            current(task, NOW),
            None,
            "the reconciler must not settle this item"
        );
        assert_eq!(standing(&c, task, NOW), Standing::Later);
        assert_eq!(standing(&c, task, now), Standing::Waits);
        let lines = super::super::deferred::due_lines(&c, "agent-herder", &clock);
        assert!(fold(&format!("{input}\n{}", lines.join("\n"))).tasks["a"].needs_owner);
    }
}

#[test]
fn a_closed_dependency_is_reviewed_at_the_fallback_without_offering_the_work() {
    let at = "2027-01-06T00:00:00Z";
    let now = super::super::parse_due(at).unwrap();
    let clock = Clock {
        now_ms: now,
        at,
        new_id: "review",
    };
    let wait = current(&fold(BASE).tasks["a"], NOW).unwrap();
    let read = reading(&json!({"state":"CLOSED"}), false, &wait);
    assert_eq!(read, Some(Reading::Waiting(Stage::Repair)));
    let wait = PullWait {
        stage: Stage::Repair,
        ..wait
    };
    for state in ["open", "blocked"] {
        let edit = json!({"type":"task","id":"a","from":"planner","lead":"planner","state":state,"pullWait":wait});
        let input = format!("{BASE}\n{edit}");
        let c = fold(&input);
        let task = &c.tasks["a"];
        assert_eq!(current(task, NOW).unwrap().stage, Stage::Repair);
        assert_eq!(standing(&c, task, now - 1), Standing::Pull);
        assert_eq!(standing(&c, task, now), Standing::Decide);
        assert!(unreadable_delivery(task, &wait, now).is_none());
        assert!(matches!(
            super::super::tree::need(&c, task, now),
            super::super::tree::Need::Decide { .. }
        ));
        assert!(super::super::deferred::offers(&c, "worker", now).is_empty());
        let letters = super::super::deferred::due_lines(&c, "agent-herder", &clock);
        let reread = fold(&format!("{input}\n{}", letters.join("\n")));
        assert!(
            reread
                .posts
                .iter()
                .any(|post| post.text.contains(PR) && post.text.contains("decide the next step"))
        );
        assert!(reread.tasks["a"].until.is_some());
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
    let wait = current(t, NOW).unwrap();
    for (read, expected) in [
        (Reading::Merged, GoalState::Done),
        (Reading::Repair("PR checks failed"), GoalState::Open),
    ] {
        let edit = update(t, wait.clone(), read, None, AT).unwrap();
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
    assert!(current(t, NOW).is_none());
}
