use super::*;
use crate::application::{
    automation_jobs::JobState,
    coordination::{
        channel::fold,
        model_results::{dispatches, WorkReceipt},
    },
};

#[test]
fn pr_waits_uses_the_latest_merge_green_report_in_either_format() {
    let job = |id: &str, workflow: &str, updated_at_ms, result: Option<Value>| JobRecord {
        id: id.into(),
        kind: "workflow".into(),
        request_key: id.into(),
        state: if result.is_some() {
            JobState::Completed
        } else {
            JobState::Running
        },
        created_at_ms: 0,
        updated_at_ms,
        owner_session_id: None,
        progress: 0,
        status_message: None,
        result,
        metadata: Some(json!({"workflow_name": workflow})),
        error: None,
    };
    let expected_pr = "https://github.com/owner/p/pull/42";
    for (report, expected) in [
        (
            json!({"going": ["owner/p#42", "not a PR", 42]}),
            Some(expected_pr),
        ),
        (
            json!({"waiting": {"checks are running": ["owner/p#42"]}}),
            Some(expected_pr),
        ),
        (
            json!({"going": [], "waiting": {"checks are running": ["owner/p#99"]}}),
            None,
        ),
        (json!({"waiting": {}}), None),
    ] {
        let jobs = [
            job("latest-report", "merge-green", 20, Some(report)),
            job("pending", "merge-green", 30, None),
            job(
                "unrelated",
                "another-workflow",
                40,
                Some(json!({"going": ["owner/p#99"]})),
            ),
            job(
                "old",
                "merge-green",
                10,
                Some(json!({"going": ["owner/p#1"]})),
            ),
        ];
        assert_eq!(
            pr_waits(jobs.iter()),
            expected
                .into_iter()
                .map(str::to_owned)
                .collect::<BTreeSet<_>>(),
        );
    }
}

fn ask(id: &str, session_ref: &str, role: WorkRole) -> Dispatch {
    Dispatch {
        run: "r1".into(),
        topic: "p".into(),
        item: id.into(),
        model: "fixture".into(),
        actual_model: None,
        at_ms: 10,
        answered_ms: None,
        session: None,
        said: Said::Waiting,
        end: End::Pending,
        work: Some(WorkReceipt {
            session_ref: session_ref.into(),
            role: Some(role),
            pr: None,
        }),
    }
}

#[test]
fn one_session_has_three_items_and_one_item_has_three_distinct_roles() {
    let c = fold(
        r#"
{"type":"task","id":"a","from":"a","text":"a","state":"active","assignee":"herder-hands-r1"}
{"type":"task","id":"b","from":"a","text":"b"}
{"type":"task","id":"c","from":"a","text":"c"}
"#,
    );
    let channels = vec![("p".into(), c)];
    let plan = plan_read::snapshot(&channels);
    let resolve = |s: &str| Some(("test-harness".into(), s.to_owned()));
    let read = Read {
        plan: &plan,
        jobs: &[],
        checks: BTreeSet::new(),
        resolve: &resolve,
        now_ms: 0,
    };
    let asks = [
        ask("a", "s1", WorkRole::Worker),
        ask("b", "s1", WorkRole::Worker),
        ask("c", "s1", WorkRole::Worker),
        ask("a", "s2", WorkRole::Repairer),
        ask("a", "s3", WorkRole::Planner),
    ];
    let edges = Edges::new(&channels, &asks);
    let c = &channels[0].1;
    let item = read.item("p", c, &c.tasks["a"], &edges, None);
    let names = item["work"]["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["label"].as_str().unwrap(), s["role"].as_str().unwrap()))
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            ("test-harness/s1", "worker"),
            ("test-harness/s2", "repairer"),
            ("test-harness/s3", "planner")
        ]
    );
    for id in ["a", "b", "c"] {
        let result = read.item("p", c, &c.tasks[id], &edges, Some("s1"));
        assert_eq!(result["work"]["sessions"].as_array().unwrap().len(), 1);
    }
    let denied = Read {
        resolve: &|_| None,
        ..read
    };
    assert_eq!(
        denied.item("p", c, &c.tasks["a"], &edges, None)["work"]["sessions"],
        json!([])
    );
}

#[test]
fn recorded_roles_and_confirmed_receipts_not_names_or_unconfirmed_creates() {
    let saved = json!({
        "dispatch": {
            "a":{"hand_out_item":["p","a"],"model":"m","dispatched_at":1,"session_ref":"s1","turn_id":"t"},
            "b":{"hand_out_item":["p","b"],"model":"m","dispatched_at":1,"session_ref":"unsent"}
        },
        "journal": {
            "start":{"settlement":{"result":{"ok":true,"value":{"start":[
                {"prompt":"a: you decide the next step of this one branch of the shared list \"p\"\nDecide"}
            ]}}}}
        }
    });
    let rows = dispatches("r", &saved, None, false);
    assert_eq!(rows[0].work.as_ref().unwrap().role, Some(WorkRole::Planner));
    assert!(rows[1].work.is_none());
    use crate::workflows::archive_policy::work_role;
    assert_eq!(work_role("a: you do this one item of the shared list \"p\".\n\nWork\n\nThe previous try did not finish it: details"), Some(WorkRole::Repairer));
    assert_eq!(
        work_role("a: you do this one item of the shared list \"p\".\n\nWork"),
        Some(WorkRole::Worker)
    );
    assert!(work_role("not a hand-out").is_none());
}

#[test]
fn only_an_exact_recorded_pull_request_can_connect_a_ci_repair() {
    let mut worker = ask("a", "worker", WorkRole::Worker);
    worker.said = Said::Done;
    worker.work.as_mut().unwrap().pr = Some("https://github.com/owner/p/pull/42".into());
    let mut repair = ask("r", "repair", WorkRole::Repairer);
    repair.topic = "ci-repair".into();
    let channels = vec![(
        "ci-repair".into(),
        fold(
            r#"{"type":"task","id":"r","from":"merge-green","text":"This pull request is finished but cannot be merged: https://github.com/owner/p/pull/42"}"#,
        ),
    )];
    let asks = [worker, repair];
    let edges = Edges::new(&channels, &asks);
    assert_eq!(edges.linked(edges.item("p", "a")).len(), 2);
    assert_eq!(edges.linked(edges.item("another-project", "a")).len(), 0);
    assert!(pull("https://github.com/owner/p/pull/42/anything").is_none());
}
