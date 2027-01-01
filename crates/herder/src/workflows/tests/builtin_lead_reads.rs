use super::*;

#[tokio::test]
async fn builtin_lead_branch_debt_reports_unmerged_branches() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    fixture_repository(&repo);
    let application = hosted(
        directory.path(),
        Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
    );
    let result = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Run {
                instance_ref: None,
                name: "example.lead-branch-debt".into(),
                args: json!({"repos": [{"path": repo.to_string_lossy(), "main": "main"}]}),
                limits: None,
                leader: None,
                request_key: None,
            }),
        )
        .await
        .unwrap();
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let run_id = result.structured_content.unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = terminal(&application, &run_id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    let report = done.result.unwrap();
    let report_repository = &report["repositories"][0];
    let branches: BTreeMap<String, Value> = report_repository["branches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|branch| {
            (
                branch["branch"].as_str().unwrap().to_owned(),
                branch.clone(),
            )
        })
        .collect();
    assert_eq!(branches.len(), 3, "{branches:?}");
    assert!(!branches.contains_key("merged"));
    assert_eq!(
        report_repository["repo"].as_str().unwrap(),
        repo.canonicalize().unwrap().to_string_lossy()
    );
    for (name, outside, unique, equivalent, remote, worktree) in [
        ("ahead", 2, 2, 0, false, true),
        ("squashed", 1, 0, 1, false, false),
        ("origin/remote-work", 1, 1, 0, true, false),
    ] {
        let branch = &branches[name];
        assert_eq!(
            (
                branch["outside_main"].as_u64(),
                branch["unique"].as_u64(),
                branch["equivalent"].as_u64(),
                branch["remote"].as_bool(),
                branch["age_days"].as_u64(),
            ),
            (
                Some(outside),
                Some(unique),
                Some(equivalent),
                Some(remote),
                Some(0)
            ),
            "{name}: {branch}"
        );
        assert_eq!(
            branch["worktree_path"].is_string(),
            worktree,
            "{name}: {branch}"
        );
    }
    assert_eq!(report["summary"][0], report_repository["summary"]);
    assert!(
        report_repository["summary"]
            .as_str()
            .unwrap()
            .contains("unmerged=3 older_than_1d=0 squash_only=1")
    );
}

#[tokio::test]
async fn builtin_lead_sessions_stalled_is_listed_and_documented() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let get = |name: &str| {
        let name = name.to_owned();
        let application = application.clone_for_task();
        async move {
            application
                .call(
                    &principal(),
                    catalog::Request::Workflow(catalog::Workflow::Get {
                        instance_ref: None,
                        name,
                    }),
                )
                .await
                .unwrap()
        }
    };
    let example = get("example.lead-sessions-stalled").await;
    assert_ne!(example.is_error, Some(true), "{example:?}");
    assert!(example.structured_content.unwrap()["workflow"]["builtin"] == json!(true));
    let reference = get("example.api").await.structured_content.unwrap()["workflow"]["source"]
        .as_str()
        .unwrap()
        .to_owned();
    for declaration in [
        "declare function git(",
        "declare function herder(",
        "example.lead-branch-debt",
        "example.lead-sessions-stalled",
    ] {
        assert!(
            reference.contains(declaration),
            "reference lacks {declaration}"
        );
    }
    assert!(
        reference.contains("stop for each open child"),
        "{reference}"
    );
}

#[test]
fn civil_day_counts_calendar_days() {
    assert_eq!(civil_day(1970, 1, 1), 0);
    assert_eq!(civil_day(2026, 12, 6) - civil_day(2026, 12, 3), 3);
    assert_eq!(civil_day(2027, 1, 1) - civil_day(2026, 12, 31), 1);
    assert_eq!(civil_day(2024, 3, 1) - civil_day(2024, 2, 28), 2);
    assert_eq!(civil_day_of("2026-12-05"), Some(civil_day(2026, 12, 5)));
    assert_eq!(civil_day_of("2026-12-05T10:00"), None);
    // Today in local time differs from the UTC day by at most one.
    let today = today_local().unwrap();
    let day_from_epoch = (unix_ms() / 1000 / 86400) as i64;
    assert!(
        (civil_day(today.0, today.1, today.2) - day_from_epoch).abs() <= 1,
        "{today:?} vs {day_from_epoch}"
    );
}

#[test]
fn reference_names_reject_options_and_ranges() {
    for valid in [
        "main",
        "feature/x",
        "release-1.2",
        "a3f0efc1",
        "origin/main",
    ] {
        assert!(valid_reference(valid), "{valid}");
    }
    for invalid in [
        "",
        "-x",
        "--upload-pack=x",
        "a..b",
        "origin/",
        ".hidden",
        "x.lock",
        "a b",
        "x;rm",
        "refs/heads//x",
    ] {
        assert!(!valid_reference(invalid), "{invalid}");
    }
}

#[tokio::test]
async fn git_read_refuses_unknown_operations_paths_and_names() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    fixture_repository(&repo);
    let plain = directory.path().to_string_lossy().into_owned();
    let application = hosted(
        directory.path(),
        Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
    );
    let read = |args: Value| {
        let application = application.clone();
        async move {
            application
                .execute_immediate(
                    "test-run",
                    &PendingCall {
                        key: "0:git".into(),
                        kind: "git".into(),
                        args,
                        issued_rev: 0,
                    },
                )
                .await
        }
    };
    for (args, expected) in [
        (json!({"op": "push", "path": plain}), "not supported"),
        (
            json!({"op": "branches", "path": "/nonexistent", "main": "main"}),
            "existing directory",
        ),
        (
            json!({"op": "branches", "path": plain, "main": "--upload-pack=x"}),
            "not a valid branch name",
        ),
        (
            json!({"op": "branches", "path": plain, "main": "main"}),
            "not a git repository",
        ),
        (
            json!({
                "op": "branches",
                "path": repo.to_string_lossy(),
                "main": "nope",
            }),
            "branch nope is not found",
        ),
    ] {
        let error = read(args).await.unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
    // The main branch may be pinned to a commit, which is what a reference comparison needs.
    let commit = std::process::Command::new("git")
        .args(["rev-parse", "main"])
        .current_dir(&repo)
        .output()
        .unwrap();
    let commit = String::from_utf8_lossy(&commit.stdout).trim().to_owned();
    let report =
        read(json!({"op": "branches", "path": repo.to_string_lossy(), "main": commit}))
            .await
            .unwrap();
    assert_eq!(report["main_commit"], json!(commit));
    assert_eq!(report["branches"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn builtin_lead_sessions_stalled_classifies_like_session_status_says() {
    let directory = tempfile::tempdir().unwrap();
    let application = hosted(
        directory.path(),
        Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
    );
    assert!(application.attach_reads(Arc::new(FakeReads)));
    let result = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Run {
                instance_ref: None,
                name: "example.lead-sessions-stalled".into(),
                args: json!({"stalled_minutes": 30}),
                limits: None,
                leader: None,
                request_key: None,
            }),
        )
        .await
        .unwrap();
    let run_id = result.structured_content.unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = terminal(&application, &run_id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    let report = done.result.unwrap();
    let stalled: Vec<(String, String)> = report["stalled"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| {
            (
                item["session_ref"].as_str().unwrap().to_owned(),
                item["reason"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        stalled,
        vec![
            ("session:stuck".into(), "running_without_activity".into()),
            ("session:failed".into(), "ended_without_answer".into()),
            ("session:silent".into(), "ended_without_answer".into()),
        ],
        "{report}"
    );
    // The script reads the clock a moment before the fake answers, so idle time is 119 or 120.
    let idle = report["stalled"][0]["idle_minutes"].as_u64().unwrap();
    assert!((119..=120).contains(&idle), "{report}");
    assert_eq!(report["checked"], json!(7));
    assert_eq!(
        report["unreadable"][0]["session_ref"],
        json!("session:closed")
    );
    assert!(
        report["unreadable"][0]["error"]
            .as_str()
            .unwrap()
            .contains("was refused: unauthorized")
    );
    assert_eq!(report["summary"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn herder_reads_only_what_the_catalog_marks_as_read() {
    let directory = tempfile::tempdir().unwrap();
    let application = hosted(
        directory.path(),
        Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None)),
    );
    let read = |args: Value| {
        let application = application.clone();
        async move {
            application
                .execute_immediate(
                    "test-run",
                    &PendingCall {
                        key: "0:herder".into(),
                        kind: "herder".into(),
                        args,
                        issued_rev: 0,
                    },
                )
                .await
        }
    };
    let list = json!({"tool": "session_list", "args": {}});
    assert!(
        read(list.clone())
            .await
            .unwrap_err()
            .contains("unavailable")
    );
    assert!(application.attach_reads(Arc::new(FakeReads)));
    assert!(
        !application.attach_reads(Arc::new(FakeReads)),
        "reads are attached once"
    );
    let mut letter = json!({"tool":"mailbox_post","args":{"topic":"project","me":"worker","text":"report"}});
    assert!(read(letter.clone()).await.unwrap_err().contains("only reads"));
    letter["args"]["nonce"] = json!("once");
    assert_eq!(read(letter).await.unwrap()["seq"], 1);
    // The words that let a letter through a mail border are the owner's, not a script's.
    let mut forged = json!({"tool":"mailbox_post","args":{"topic":"project","me":"worker","text":"report","nonce":"forged","ownerSaid":"ok"}});
    assert!(read(forged.clone()).await.unwrap_err().contains("not a script's to give"));
    forged["tool"] = json!("goal_set");
    forged["args"] = json!({"topic":"project","me":"worker","text":"cut","ownerSaid":"ok"});
    assert!(read(forged).await.unwrap_err().contains("not a script's to give"));
    let mut seat = json!({"tool":"mailbox_join","args":{"topic":"project","me":"limit-deputy","session":"session:deputy","role":"deputy","about":"a"}});
    read(seat.clone()).await.expect("the deputy of limit-handover takes its place");
    seat["args"]["ownerSaid"] = json!("take it");
    assert!(read(seat).await.unwrap_err().contains("only reads"));
    for (args, expected) in [
        (
            json!({"tool": "workflow_run", "args": { "name": "x", "args": {}}}),
            "only reads",
        ),
        (
            json!({"tool": "deliver_message", "args": { "session_ref": "s", "message": "m", "mode": "current", "request_key": "k"}}),
            "only reads",
        ),
        (
            json!({"tool": "nope", "args": {"action": "list"}}),
            "not a known read",
        ),
        (
            json!({"tool": "session_list", "args": {"bogus": 1}}),
            "is not valid: unknown field `bogus`",
        ),
        (
            json!({"tool": "session_status", "args": { "session_ref": "session:closed"}}),
            "was refused: unauthorized",
        ),
    ] {
        let error = read(args).await.unwrap_err();
        assert!(error.contains(expected), "{error}");
    }
    assert_eq!(
        read(list).await.unwrap()["sessions"]
            .as_array()
            .unwrap()
            .len(),
        7
    );
    // A script cannot reach a mutation through herder() either.
    let job = application
        .start_run(
            "mutation".into(),
            "export default async function main() {\n  const t = await now();\n  return await herder(\"workflow_run\", { name: \"x\", args: {} });\n}".into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Failed, "{done:?}");
    assert!(done.error.unwrap().contains("only reads"));
}
