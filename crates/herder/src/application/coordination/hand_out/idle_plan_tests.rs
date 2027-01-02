use super::*;
use crate::application::coordination::channel::{
    decide_task, Clock, GoalLine, TaskDecision, TaskLine,
};

const NOW: i64 = 12 * 60 * 60 * 1000;

fn settings() -> WorkerModels {
    let mut set = models();
    set.sizes
        .insert(Size::L, vec![worker_models::Level::One("GLM".into())]);
    set
}

fn scan(file: &str, places: usize, models: &WorkerModels) -> Vec<Start> {
    startable(
        configured,
        &fold(file),
        "p",
        models,
        places,
        NOW,
        "r1",
        &[],
        &mut Slots::default(),
    )
}

fn direction(id: &str, extra: &str) -> String {
    item(
        id,
        &format!(r#","level":"direction","at":"1970-01-01"{extra}"#),
    ) + &item(
        &format!("moving-{id}"),
        &format!(r#","parent":"{id}","state":"active","assignee":"herder-hands-worker""#),
    )
}

fn deferred(id: &str, parent: &str, extra: &str) -> String {
    item(
        id,
        &format!(
            r#","parent":"{parent}","until":"its direction picks it","note":"after more urgent work","at":"1970-01-01T11:00:00Z"{extra}"#
        ),
    )
}

#[test]
fn spare_place_goes_to_one_direction_with_the_most_put_off_work() {
    let file = direction("small", "")
        + &deferred("only-small", "small", "")
        + &direction("wide", "")
        + &deferred("wide-first", "wide", r#","after":["closed"]"#)
        + &deferred("wide-second", "wide", "")
        + &item("closed", r#","state":"done","note":"verified""#)
        + &item("ready", r#","size":"S""#)
        + &item("needs-size", "")
        + &item(
            "already-assigned",
            r#","assignee":"lead","at":"1970-01-01""#,
        );
    let set = settings();
    let starts = scan(&file, 5, &set);
    assert_eq!(
        starts
            .iter()
            .map(|s| (s.id.as_str(), s.planner))
            .collect::<Vec<_>>(),
        [("ready", false), ("wide", true),]
    );
    let prompt = &starts[1].prompt;
    for part in [
        "places are free",
        "Start up to ten",
        r#"state "open""#,
        r#"until """#,
        r#"due """#,
        "absolute cwd",
        "only with proof",
        "duplicates",
        "named outside event",
        "Begin result with one plain Russian sentence for the owner",
        "- wide-first:",
        "- wide-second:",
        "its direction picks it",
        "after more urgent work",
        "Free items without a size or assignee",
        "- needs-size:",
    ] {
        assert!(prompt.contains(part), "{part}: {prompt}");
    }
    for part in ["only-small", "already-assigned", "- ready:"] {
        assert!(!prompt.contains(part), "{part}: {prompt}");
    }
    assert!(
        scan(&file, 2, &set).is_empty(),
        "moving workers occupy all places"
    );
    let full = scan(&file, 3, &set);
    assert_eq!(full.len(), 1);
    assert_eq!(full[0].id, "ready");
}

#[test]
fn no_early_planner_for_protected_or_held_work() {
    let set = settings();
    for extra in [
        r#","remind":true"#,
        r#","needsOwner":true,"question":{"text":"Ждём?","by":"lead","options":["Да","Нет"]}"#,
        r#","assignee":"lead""#,
        r#","after":["moving-plan"]"#,
    ] {
        let file = direction("plan", "") + &deferred("off", "plan", extra);
        assert!(scan(&file, 4, &set).is_empty(), "{extra}");
    }
    let held = direction("plan", r#","lead":"lead""#) + &deferred("off", "plan", "");
    assert!(scan(&held, 4, &set).is_empty());

    let file = direction("plan", "") + &deferred("off", "plan", "");
    for (at, starts) in [("06:00:00", 1), ("06:00:01", 0)] {
        let recent = file.clone()
            + &item(
                "plan",
                &format!(r#","at":"1970-01-01T{at}Z","note":"decision""#),
            );
        assert_eq!(scan(&recent, 4, &set).len(), starts, "{at}");
    }
}

#[test]
fn regular_work_and_settings_take_precedence_over_the_review() {
    let file = direction("plan", "") + &deferred("off", "plan", "");
    let mut set = settings();
    set.planner = Some(false);
    assert!(scan(&file, 4, &set).is_empty());
    set.projects.get_mut("p").unwrap().planner = Some(true);
    set.projects.get_mut("p").unwrap().hand_out = false;
    assert!(scan(&file, 4, &set).is_empty());
    set.projects.get_mut("p").unwrap().hand_out = true;

    let no_route = file.clone() + &item("unsent", r#","size":"M""#);
    assert!(scan(&no_route, 4, &set).is_empty());
    let ordinary = file.clone() + &item("normal-plan", r#","level":"direction""#);
    let starts = scan(&ordinary, 4, &set);
    assert_eq!(starts.len(), 1);
    assert_eq!(starts[0].id, "normal-plan");

    let occupied = file
        + &item(
            "planning-condition",
            r#","state":"active","until":"a condition","assignee":"herder-hands-plan""#,
        );
    assert!(scan(&occupied, 4, &set).is_empty());
}

fn claim(file: &str, id: &str, me: &str) -> TaskDecision {
    let clock = Clock {
        at: "1970-01-01T12:00:00Z",
        now_ms: NOW,
        new_id: "test",
    };
    let line = TaskLine {
        id: id.into(),
        goal: GoalLine {
            from: me.into(),
            state: Some(GoalState::Active),
            ..GoalLine::default()
        },
        ..TaskLine::default()
    };
    decide_task(&fold(file), "p", line, &clock).unwrap()
}

#[test]
fn early_claim_is_checked_again_and_excludes_a_second_planner() {
    let file = direction("plan", "") + &deferred("off", "plan", "");
    let start = scan(&file, 4, &settings()).pop().unwrap();
    let first = claim(&file, &start.id, &start.me);
    assert!(first.held_by.is_none());
    assert_eq!(first.task.assignee.as_deref(), Some(start.me.as_str()));
    let occupied = file.clone()
        + &first.line.unwrap()
        + "\n"
        + &direction("second", "")
        + &deferred("second-off", "second", "");
    let second = claim(&occupied, "second", "herder-hands-r2");
    assert!(second.line.is_none());
    assert_eq!(second.held_by.as_deref(), Some(start.me.as_str()));

    let finished = file + &item("off", r#","state":"done","note":"proof""#);
    let stale = claim(&finished, "plan", &start.me);
    assert!(stale.line.is_none());
    assert!(stale.held_by.is_some());
}

#[test]
fn an_expired_leaf_with_a_condition_can_be_reclaimed_as_work() {
    let file = item(
        "work",
        r#","state":"active","assignee":"herder-hands-old","size":"S","until":"a condition","at":"1969-12-31T12:00:00Z""#,
    );
    let start = scan(&file, 1, &settings()).pop().unwrap();
    assert!(!start.planner);
    let taken = claim(&file, &start.id, &start.me);
    assert!(taken.held_by.is_none());
    assert!(taken.line.is_some());
    assert_eq!(taken.task.assignee.as_deref(), Some(start.me.as_str()));
}

#[test]
fn tries_the_next_direction_if_the_first_has_no_folder() {
    let file = direction("wide", "")
        + &deferred("wide-first", "wide", "")
        + &deferred("wide-second", "wide", "")
        + &direction("runnable", "")
        + &deferred("runnable-off", "runnable", r#","cwd":"/srv/other""#);
    let starts = startable(
        |_, _, task| task.cwd.clone(),
        &fold(&file),
        "p",
        &settings(),
        5,
        NOW,
        "r1",
        &[],
        &mut Slots::default(),
    );
    assert_eq!(starts.len(), 1);
    assert!(starts[0].planner);
    assert_eq!(starts[0].id, "runnable");
    assert_eq!(starts[0].folder, "/srv/other");
}

#[test]
fn early_review_never_lists_owner_work_named_events_or_real_dates() {
    let file = direction("plan", "")
        + &deferred("eligible", "plan", "")
        + &deferred("owner", "plan", "").replace(r#""from":"lead""#, r#""from":"owner""#)
        + &deferred("external", "plan", "").replace("its direction picks it", "when the client replies")
        + &deferred("date", "plan", r#","due":"1970-01-03T08:00:00Z""#)
        + &deferred("review-date", "plan", r#","due":"1970-01-08T07:00:00Z""#);
    let starts = scan(&file, 4, &settings());
    assert_eq!(starts.len(), 1);
    let prompt = &starts[0].prompt;
    assert!(prompt.contains("- eligible:"));
    assert!(prompt.contains("- review-date:"));
    for id in ["owner", "external", "date"] {
        assert!(!prompt.contains(&format!("- {id}:")), "{id}: {prompt}");
    }
    let waiting_owner = direction("owner-decision", r#","needsOwner":true"#)
        + &deferred("off", "owner-decision", "");
    assert!(scan(&waiting_owner, 4, &settings()).is_empty());
}
