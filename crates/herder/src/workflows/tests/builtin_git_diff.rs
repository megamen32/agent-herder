use super::*;

#[test]
fn parallel_ask_factories_replay_in_stable_order() {
    let compiled = compile_workflow(
        r#"export default async function main() {
  const tasks = [() => ask("first"), () => ask("second")];
  return await Promise.all(tasks.map(task => task()));
}"#,
    )
    .unwrap();
    let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null)
    else {
        panic!("both asks should be pending");
    };
    assert_eq!(
        pending
            .iter()
            .map(|call| call.key.as_str())
            .collect::<Vec<_>>(),
        ["0:agent.ask", "1:agent.ask"]
    );
    let mut journal = Journal::new();
    add(&mut journal, "1:agent.ask", json!("second done"));
    let StepResult::Suspended(pending) = run_step(&compiled, &journal, &Value::Null) else {
        panic!("the first ask should still be pending");
    };
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].key, "0:agent.ask");
    add(&mut journal, "0:agent.ask", json!("first done"));
    assert_eq!(
        run_step(&compiled, &journal, &Value::Null),
        StepResult::Completed(json!(["first done", "second done"]))
    );
}

#[tokio::test]
async fn builtin_definitions_are_prefixed_marked_and_reserved() {
    let directory = tempfile::tempdir().unwrap();
    let application =
        Arc::new(WorkflowApplication::open(&directory.path().join("owner.db")).unwrap());
    let list = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::List { instance_ref: None, archived: None }),
        )
        .await
        .unwrap();
    let workflows = list.structured_content.unwrap()["workflows"]
        .as_array()
        .unwrap()
        .clone();
    let api = workflows
        .iter()
        .find(|workflow| workflow["name"] == "example.api")
        .expect("builtin API reference is listed");
    assert_eq!(api["builtin"], json!(true));
    assert!(api.get("source").is_none(), "list stays small");
    let got = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Get {
                instance_ref: None,
                name: "example.api".into(),
            }),
        )
        .await
        .unwrap();
    assert_ne!(got.is_error, Some(true));
    let got = got.structured_content.unwrap();
    let reference = got["workflow"]["source"].as_str().unwrap();
    assert!(
        reference.contains(FACADE_DTS),
        "reference drifted from the facade"
    );
    assert!(
        validate_source(reference).is_ok(),
        "reference must compile against the facade"
    );
    let run = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Run {
                instance_ref: None,
                name: "example.api".into(),
                args: Value::Null,
                limits: None,
                leader: None,
                request_key: None,
            }),
        )
        .await
        .unwrap();
    let run_id = run.structured_content.unwrap()["run_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let done = terminal(&application, &run_id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");

    let user_copy = "export default async function main() {\n  return \"user copy\";\n}";
    for (name, expected) in [
        ("example.mine", "workflow_name_reserved"),
        ("lead-branch-debt", "saved"),
    ] {
        let result = application
            .call(
                &principal(),
                catalog::Request::Workflow(catalog::Workflow::Save {
                    instance_ref: None,
                    name: name.into(),
                    source: Some(user_copy.into()),
                    triggers: None,
                    expected_revision: None,
                    keep_days: None,
                }),
            )
            .await
            .unwrap();
        if expected == "saved" {
            assert_ne!(result.is_error, Some(true), "{result:?}");
        } else {
            assert_eq!(result.structured_content.unwrap()["code"], json!(expected));
        }
    }
    // A user's definition keeps its plain name and is still read from state.
    let got = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Get {
                instance_ref: None,
                name: "lead-branch-debt".into(),
            }),
        )
        .await
        .unwrap();
    let workflow = got.structured_content.unwrap()["workflow"].clone();
    assert_eq!(workflow["source"], json!(user_copy));
    assert_eq!(workflow["builtin"], json!(false));
}

#[tokio::test]
async fn git_diff_validates_refs_paths_and_reports_truncation() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    fixture_repository(&repo);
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
    let repo_path = repo.to_string_lossy().to_string();
    assert!(
        read(json!({"op":"diff","path":repo_path,"base":"nope","head":"main"}))
            .await
            .unwrap_err()
            .contains("git diff ref validation")
    );
    assert!(read(json!({"op":"diff","path":repo_path,"base":"main","head":"ahead","files":["../secret"]}))
        .await
        .unwrap_err()
        .contains("repository-relative"));
    assert!(read(json!({"op":"diff","path":repo_path,"base":"main","head":"ahead","files":["file.txt",1]}))
        .await
        .unwrap_err()
        .contains("array of strings"));
    let report = read(json!({
        "op":"diff",
        "path":repo_path,
        "base":"main",
        "head":"ahead",
        "max_bytes":1
    }))
    .await
    .unwrap();
    assert_eq!(report["truncated"], json!(true));
    assert!(!report["omitted"].as_array().unwrap().is_empty());
    assert_eq!(report["files"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn git_diff_preserves_non_ascii_and_literal_pathspecs() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("café.txt"), "base\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "base"]);
    git(&["switch", "-q", "-c", "feature"]);
    std::fs::write(repo.join("café.txt"), "changed\n").unwrap();
    std::fs::write(repo.join("a[1].txt"), "literal\n").unwrap();
    std::fs::write(repo.join("a1.txt"), "decoy\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "change"]);
    let report = git_diff(
        &repo.to_string_lossy(),
        "main",
        "feature",
        None,
        120_000,
        false,
    )
    .await
    .unwrap();
    assert!(
        report["files"]
            .as_array()
            .unwrap()
            .iter()
            .any(|file| file["path"] == "café.txt")
    );

    let report = git_diff(
        &repo.to_string_lossy(),
        "main",
        "feature",
        Some(vec!["a[1].txt".into()]),
        120_000,
        false,
    )
    .await
    .unwrap();
    assert_eq!(
        report["files"],
        json!([
            {"path": "a[1].txt", "status": "A", "additions": 1, "deletions": 0}
        ])
    );
    let diff = report["diff"].as_str().unwrap();
    assert!(diff.contains("diff --git a/a[1].txt b/a[1].txt"));
    assert!(!diff.contains("a1.txt"));
}

#[tokio::test]
async fn git_diff_omits_a_partially_visible_file() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    fixture_repository(&repo);
    let path = repo.to_str().unwrap();
    let selected = Some(vec!["d.txt".into()]);
    let full = git_diff(path, "main", "ahead", selected.clone(), 120_000, true)
        .await
        .unwrap();
    let in_hunk = full["diff"].as_str().unwrap().find("+d").unwrap() + 1;
    for limit in [1, in_hunk] {
        let report = git_diff(path, "main", "ahead", selected.clone(), limit, true)
            .await
            .unwrap();
        assert_eq!(report["truncated"], true);
        assert_eq!(report["omitted"], json!(["d.txt"]), "limit {limit}");
    }
}

#[tokio::test]
async fn split_review_uses_the_initial_git_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    fixture_repository(&repo);
    let path = repo.to_str().unwrap();
    let source = "async function main(path) { return await review({ path, base: 'main', head: 'ahead', focus: 'bugs', acceptance: 'safe' }); }";
    let initial = git_diff(path, "main", "ahead", None, 1, false)
        .await
        .unwrap();
    git(
        &repo,
        GIT_OUTPUT_LIMIT,
        &["update-ref", "refs/heads/ahead", "main"],
    )
    .await
    .unwrap();
    let mut journal = Journal::new();
    add(&mut journal, "0:git", initial);
    for file in ["d.txt", "e.txt"] {
        let StepResult::Suspended(pending) = run_step(source, &journal, &json!(path)) else {
            panic!("expected a per-file diff for {file}");
        };
        let call = &pending[0];
        assert_eq!(call.args["files"], json!([file]));
        let report = git_diff(
            path,
            call.args["base"].as_str().unwrap(),
            call.args["head"].as_str().unwrap(),
            Some(vec![file.into()]),
            120_000,
            false,
        )
        .await
        .unwrap();
        assert_eq!(report["files"][0]["path"], file);
        assert!(
            report["diff"]
                .as_str()
                .unwrap()
                .contains(&format!("b/{file}"))
        );
        add(&mut journal, &call.key, report);
    }
    let StepResult::Suspended(pending) = run_step(source, &journal, &json!(path)) else {
        panic!("expected asks for both reviewed files");
    };
    assert_eq!(pending.len(), 2);
    for (call, file) in pending.iter().zip(["d.txt", "e.txt"]) {
        assert_eq!(call.kind, "agent.ask");
        assert!(
            call.args["prompt"]
                .as_str()
                .unwrap()
                .contains(&format!("b/{file}"))
        );
    }
}

#[tokio::test]
async fn bounded_diff_includes_call_sites_for_exported_bindings() {
    let directory = tempfile::tempdir().unwrap();
    let repo = directory.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(&repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("module.ts"), "const placeholder = 1;\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "base"]);
    git(&["switch", "-q", "-c", "feature"]);
    std::fs::write(
        repo.join("module.ts"),
        "export const exportedValue = () => 1;\nconst caller = exportedValue();\n",
    )
    .unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "export"]);
    let report = git_diff(
        &repo.to_string_lossy(),
        "main",
        "HEAD",
        None,
        120_000,
        false,
    )
    .await
    .unwrap();
    assert!(
        report["diff"]
            .as_str()
            .unwrap()
            .contains("--- bounded call sites for exportedValue ---")
    );
    let path = repo.to_str().unwrap();
    let patch = git_diff(path, "main", "HEAD", None, 120_000, true)
        .await
        .unwrap();
    let patch_len = patch["diff"].as_str().unwrap().len();
    let source = "async function main() { return await review({ path: 'repo', base: 'main', head: 'HEAD', focus: 'bugs', acceptance: 'safe' }); }";
    for (limit, expected_truncated) in [(patch_len + 5, false), (patch_len - 1, true)] {
        let bounded = git_diff(path, "main", "HEAD", None, limit, false)
            .await
            .unwrap();
        assert_eq!(bounded["truncated"], expected_truncated);
        assert!(bounded["diff"].as_str().unwrap().len() <= limit);
        let mut journal = Journal::new();
        add(&mut journal, "0:git", bounded.clone());
        add(&mut journal, "1:git", bounded);
        let result = run_step(source, &journal, &Value::Null);
        if expected_truncated {
            assert!(
                matches!(result, StepResult::Failed(e) if e.contains("review input is truncated"))
            );
        } else {
            assert!(
                matches!(result, StepResult::Suspended(calls) if calls[0].kind == "agent.ask")
            );
        }
    }
}
