use super::*;
use crate::adapters::chatgpt::{Role, autopilot_loop::{Correction, State}};
use crate::workflows::autopilot::{LastStop, roles::Reservation};

fn goal(session: Option<&str>, at: &str, state: GoalState) -> Goal {
    Goal { from: "a".into(), text: "ship".into(), session: session.map(Into::into), at: Some(at.into()), state, ..Goal::default() }
}

fn record_with(corrections: usize, declared: Option<Value>) -> ChatRecord {
    let mut state = State::new("run".into(), 0);
    state.corrections = (0..corrections)
        .map(|n| Correction { result_id: n.to_string(), text: format!("fix {n}"), confirmed: true })
        .collect();
    let mut record = ChatRecord::new("oc", "session:1");
    record.runtime.run = Some(Run {
        state,
        cursor: String::new(),
        expected_user: None,
        human: vec![],
        goal: None,
        result: String::new(),
        callback: None,
        reservation: Reservation { worker: "w".into(), summarizer: "s".into(), leader: "l".into() },
        progress: None,
        declared,
        command_ms: None, facts: None,
    });
    record
}

fn stopped(reason: &str) -> ChatRecord {
    let mut record = ChatRecord::new("oc", "session:1");
    record.last_stop = Some(LastStop { reason: reason.into(), at: 1, task: None });
    record
}

#[test]
fn a_session_has_its_latest_goal() {
    let item = |topic: &str, goal| Declared { topic: topic.into(), goal };
    let goals = by_session(vec![
        item("t1", goal(Some("session:1"), "2026-01-02T00:00:00Z", GoalState::Done)),
        item("t2", goal(Some("session:1"), "2026-01-01T00:00:00Z", GoalState::Active)),
        item("t3", goal(None, "2026-01-03T00:00:00Z", GoalState::Active)),
    ]);
    assert_eq!(goals.len(), 1);
    assert_eq!(for_run(&goals["session:1"], None).unwrap().topic, "t1");
}

#[test]
fn a_goal_of_an_earlier_task_is_not_shown() {
    let command = |seconds: Option<f64>| {
        vec![NormalizedMessage { question: None,
            id: "cmd".into(),
            role: Role::User,
            text: "/goal ship".into(),
            attachments: vec![],
            create_time: seconds,
            model: None,
            phase: None,
            completion_status: None,
            end_turn: None, tools: None, effort: None,
        }]
    };
    let earlier = goal(None, "1970-01-01T00:01:40Z", GoalState::Done);
    let run = |windows: &[Vec<NormalizedMessage>], goal: Option<&Goal>| {
        let mut run = record_with(0, None).runtime.run.unwrap();
        windows.iter().for_each(|messages| refresh(&mut run, Some(Brief { goal, facts: None, topic: None }), messages, "cmd"));
        run.declared
    };
    for (seconds, shown) in [(Some(99.0), true), (Some(101.0), false), (None, true)] {
        assert_eq!(run(&[command(seconds)], Some(&earlier)).is_some(), shown, "{seconds:?}");
    }
    assert_eq!(run(&[command(Some(101.0)), vec![]], Some(&earlier)), None, "the command has left the window");
    assert_eq!(run(&[command(None)], Some(&earlier)).unwrap()["state"], "done");
    assert_eq!(run(&[command(None)], None), None);
}

#[test]
fn the_leader_decides_the_state_of_a_declared_goal() {
    let shown = || Some(json!({"goal": "ship", "check": null, "since": null}));
    let other = || Some(json!({"goal": "ship", "check": null, "since": "2025-01-01T00:00:00Z"}));
    let cases = [
        ("a correction returns done to work", record_with(0, shown()), record_with(1, shown()), GoalState::Done, Some(GoalState::Active)),
        ("a correction returns blocked to work", record_with(1, shown()), record_with(2, shown()), GoalState::Blocked, Some(GoalState::Active)),
        ("an active goal stays as it is", record_with(0, shown()), record_with(1, shown()), GoalState::Active, None),
        ("nothing was decided", record_with(1, shown()), record_with(1, shown()), GoalState::Done, None),
        ("an accepted result closes it", record_with(1, shown()), stopped("done"), GoalState::Active, Some(GoalState::Done)),
        ("an off cancels it", record_with(1, shown()), stopped("disabled by human"), GoalState::Active, Some(GoalState::Cancelled)),
        ("another stop says nothing", record_with(1, shown()), stopped("turn failed"), GoalState::Active, None),
        ("the goal is of another task", record_with(0, None), record_with(1, None), GoalState::Done, None),
        ("the accepted result was of a goal the agent has since replaced", record_with(1, other()), stopped("done"), GoalState::Active, None),
        ("the returned result was of a replaced goal", record_with(0, other()), record_with(1, shown()), GoalState::Done, None),
        ("an off cancels the replacing goal too", record_with(1, other()), stopped("disabled by human"), GoalState::Active, Some(GoalState::Cancelled)),
        ("an old stop", stopped("done"), stopped("done"), GoalState::Active, None),
    ];
    for (name, before, after, state, expected) in cases {
        let line = verdict_line(&before, &after, &goal(None, "2026-01-01T00:00:00Z", state));
        assert_eq!(line.and_then(|line| line.state), expected, "{name}");
    }
}

#[test]
fn the_run_keeps_its_id_when_another_goal_is_filed() {
    let row = |id: &str, topic: &str, at: &str| Declared {
        topic: topic.into(),
        goal: Goal { id: Some(id.into()), ..goal(Some("session:1"), at, GoalState::Active) },
    };
    let goals = [
        row("g-one", "p", "2026-01-01T00:00:00Z"),
        row("g-two", "p", "2026-01-02T00:00:00Z"),
        row("g-one", "q", "2026-01-03T00:00:00Z"),
    ];
    let before = record_with(0, Some(json!({"goalId":"g-one","topic":"p","goal":"ship","check":null,"since":null})));
    let run = before.runtime.run.as_ref();
    assert_eq!(for_run(&goals, run), Some(&goals[0]));
    assert_eq!(for_run(&goals[1..], run), None);
    assert!(verdict_line(&before, &stopped("done"), &goals[1].goal).is_none());
}

#[test]
fn a_legacy_run_keeps_the_claim_it_already_showed() {
    let row = |id: &str, topic: &str, when: &str, state| Declared {
        topic: topic.into(),
        goal: Goal {
            id: Some(id.into()),
            since: Some(when.into()),
            ..goal(Some("session:1"), when, state)
        },
    };
    let when = "2026-01-01T00:00:00Z";
    let old = row("legacy:a", "old", when, GoalState::Done);
    let same_start = row("g-other", "other", when, GoalState::Active);
    let newer = row("g-new", "new", "2026-01-02T00:00:00Z", GoalState::Done);
    let shown = json!({"goal":"ship","check":null,"since":when,"state":"done"});
    let before = record_with(0, Some(shown.clone()));
    let mut run = before.runtime.run.clone().unwrap();
    let goals = [old.clone(), newer.clone()];
    assert_eq!(for_run(&goals, Some(&run)), Some(&old));
    assert_eq!(for_run(&[newer], Some(&run)), None);
    assert_eq!(for_run(&[old.clone(), same_start], Some(&run)), None);
    assert_eq!(
        verdict_line(&before, &record_with(1, None), &old.goal).and_then(|line| line.state),
        Some(GoalState::Active)
    );
    refresh(&mut run, None, &[], "cmd");
    assert_eq!(run.declared, Some(shown));
    refresh(
        &mut run,
        Some(Brief { goal: Some(&old.goal), topic: Some(&old.topic), facts: None }),
        &[],
        "cmd",
    );
    assert_eq!(run.declared.as_ref().unwrap()["goalId"], "legacy:a");
    assert_eq!(run.declared.as_ref().unwrap()["topic"], "old");
}
