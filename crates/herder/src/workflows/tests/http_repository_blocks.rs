use super::*;

#[tokio::test]
async fn http_retries_bounds_sizes_and_redacts_headers_cookies_and_secret_echoes() {
    use tokio::io::AsyncWriteExt;

    let listener = crate::test_ports::loopback_listener_async();
    let address = listener.local_addr().unwrap();
    let observed = Arc::new(Mutex::new(Vec::<String>::new()));
    let server_observed = Arc::clone(&observed);
    let server = tokio::spawn(async move {
        for attempt in 0..2 {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0; 8192];
            let read = socket.read(&mut request).await.unwrap();
            server_observed
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&request[..read]).into_owned());
            let response = if attempt == 0 {
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
            } else {
                let body = r#"{"echo":"top\"secret","ok":true}"#;
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nX-Api-Key: top-secret\r\nX-Safe: visible\r\nSet-Cookie: sid=cookie-secret; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
            };
            socket.write_all(response.as_bytes()).await.unwrap();
        }
    });
    let request: WorkflowHttpRequest = serde_json::from_value(json!({
        "method":"GET",
        "url":format!("http://{address}/resource"),
        "query":{"token":{"secretRef":"query"}},
        "headers":{"Authorization":{"secretRef":"auth"}},
        "cookies":{"session":{"secretRef":"cookie"}},
        "body":{"credential":{"secretRef":"body"}},
        "retries":1,
        "redirects":0,
        "maxResponseBytes":1024,
    }))
    .unwrap();
    let raw = execute_http_request(
        request,
        |reference| {
            Ok(match reference {
                "query" => "query-secret",
                "auth" => "auth-secret",
                "cookie" => "cookie-secret",
                "body" => "top\"secret",
                _ => return Err("unknown test secret".into()),
            }
            .into())
        },
        true,
    )
    .await
    .unwrap();
    server.await.unwrap();
    assert_eq!(raw.status, 200);
    assert_eq!(observed.lock().unwrap().len(), 2);
    let sent = observed.lock().unwrap()[1].clone();
    assert!(sent.contains("token=query-secret"), "{sent}");
    assert!(sent.contains("authorization: auth-secret"), "{sent}");
    assert!(sent.contains("cookie: session=cookie-secret"), "{sent}");

    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    application.workflows.save_source("sample", "async function main() {}", Some(0)).unwrap();
    let run = application
        .jobs
        .admit(
            "workflow",
            "http-redaction",
            None,
            Some(json!({"workflow":"sample","definition_revision":1})),
            |_| false,
        )
        .unwrap()
        .0;
    let projected = application
        .project_http_response(&run.id, "0:http", Some("https://example.com"), raw)
        .unwrap();
    let serialized = projected.to_string();
    assert!(!serialized.contains("top\\\"secret"), "{serialized}");
    assert!(!serialized.contains("cookie-secret"), "{serialized}");
    assert_eq!(projected["headers"]["x-api-key"], json!(["[REDACTED]"]));
    assert_eq!(projected["headers"]["x-safe"], json!(["visible"]));
    assert!(projected["cookies"][0]["value"]["secretRef"].is_string());
    assert_eq!(projected["json"]["echo"], "[REDACTED]");

    let oversized: WorkflowHttpRequest = serde_json::from_value(json!({
        "url":"https://example.com",
        "body":"x".repeat(HTTP_REQUEST_LIMIT + 1),
    }))
    .unwrap();
    assert!(
        materialize_http_request(oversized, |_| Err("unused".into()), false)
            .err()
            .unwrap()
            .contains("exceeds 1 MiB")
    );
    let too_many_retries: WorkflowHttpRequest = serde_json::from_value(json!({
        "url":"https://example.com",
        "retries":HTTP_RETRY_LIMIT + 1,
    }))
    .unwrap();
    assert!(
        materialize_http_request(too_many_retries, |_| Err("unused".into()), false).is_err()
    );

    let listener = crate::test_ports::loopback_listener_async();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = [0; 1024];
        let _ = socket.read(&mut request).await.unwrap();
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n12345",
            )
            .await
            .unwrap();
    });
    let bounded: WorkflowHttpRequest = serde_json::from_value(json!({
        "url":format!("http://{address}/large"),
        "maxResponseBytes":4,
    }))
    .unwrap();
    assert_eq!(
        execute_http_request(bounded, |_| Err("unused".into()), true)
            .await
            .err()
            .unwrap(),
        "HTTP response exceeds configured size limit"
    );
    server.await.unwrap();
}

#[test]
fn wait_timer_is_a_durable_pending_call() {
    let source =
        "async function main() { await wait({ kind: 'timer', delayMs: 10 }); return 1; }";
    assert_eq!(
        run_step(source, &Journal::new(), &Value::Null),
        StepResult::Suspended(vec![PendingCall {
            key: "0:wait".into(),
            kind: "wait".into(),
            args: json!({"kind":"timer","delayMs":10}),
            issued_rev: 0,
        }])
    );
}

#[test]
fn repository_replaces_definitions_atomically_and_reopens() {
    let directory = tempfile::tempdir().unwrap();
    let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let definition = WorkflowDefinition {
        name: "pong".into(),
        source: "async function main() { return await now(); }".into(),
        triggers: None,
        revision: 0,
        updated_at_ms: 0,
        builtin: false, keep_days: None, used_at_ms: None,
    };
    let definition = repository.save(definition).unwrap();
    assert_eq!(repository.get("pong").unwrap(), Some(definition.clone()));
    let reopened = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let saved: Vec<_> = reopened
        .list()
        .unwrap()
        .into_iter()
        .filter(|item| !item.builtin)
        .collect();
    assert_eq!(saved, vec![definition]);
}

#[test]
fn repository_rejects_javascript_parse_errors_before_persisting() {
    let directory = tempfile::tempdir().unwrap();
    let repository = WorkflowRepository::open(directory.path().join("workflows.json")).unwrap();
    let result = repository.save(WorkflowDefinition {
        name: "broken".into(),
        source: "async function main( {".into(),
        triggers: None,
        revision: 0,
        updated_at_ms: 0,
        builtin: false, keep_days: None, used_at_ms: None,
    });
    assert!(result.is_err());
    assert!(
        repository.list().unwrap().iter().all(|item| item.builtin),
        "only built-in definitions are listed"
    );
}

#[test]
fn workflow_save_serializes_independent_repository_handles() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("owner.workflows.json");
    let repositories = [WorkflowRepository::open(&path).unwrap(), WorkflowRepository::open(&path).unwrap()];
    let lock = fs::File::create(path.with_extension("workflows.lock")).unwrap();
    lock.lock().unwrap();
    std::thread::scope(|scope| {
        let (saved, finished) = std::sync::mpsc::channel();
        for (name, repository) in ["first", "second"].into_iter().zip(repositories) {
            let saved = saved.clone();
            scope.spawn(move || {
                let result = repository.save(WorkflowDefinition {
                    name: name.into(),
                    source: "export default async function main() {}".into(),
                    triggers: None,
                    revision: 0,
                    updated_at_ms: 0,
                    builtin: false, keep_days: None, used_at_ms: None,
                });
                saved.send(result).unwrap();
            });
        }
        let while_locked = finished.recv_timeout(std::time::Duration::from_secs(2));
        lock.unlock().unwrap();
        assert!(matches!(
            while_locked,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        ));
        for _ in 0..2 {
            finished.recv().unwrap().unwrap();
        }
    });
    let repository = WorkflowRepository::open(path).unwrap();
    assert!(repository.get("first").unwrap().is_some());
    assert!(repository.get("second").unwrap().is_some());
}

#[tokio::test]
async fn shared_workflow_tick_only_resumes_its_owner_and_codex_resumes_legacy() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let mut codex = hosted(directory.path(), Arc::new(FakeReads));
    let mut opencode = hosted(directory.path(), Arc::new(FakeReads));
    let codex_app = Arc::get_mut(&mut codex).unwrap();
    Arc::get_mut(codex_app.host.as_mut().unwrap())
        .unwrap()
        .instance_ref = "codex".into();
    let opencode_app = Arc::get_mut(&mut opencode).unwrap();
    Arc::get_mut(opencode_app.host.as_mut().unwrap())
        .unwrap()
        .instance_ref = "opencode".into();
    opencode_app.owns_legacy_jobs = false;
    let run = codex
        .start_run(
            "owned".into(),
            "export default async function main() { await sleep(0); return 'owned'; }".into(),
            json!({}),
        )
        .unwrap();
    let legacy = codex.jobs.start("workflow", "legacy", None).unwrap();
    codex
        .advance(
            legacy.id.clone(),
            "async function main() { await sleep(0); return 'legacy'; }".into(),
            Journal::new(),
        )
        .await;
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while codex.jobs.get(&run.id).unwrap().unwrap().state != JobState::Waiting {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    for (id, owner) in [(&run.id, Some("codex")), (&legacy.id, None)] {
        let stored = WorkflowApplication::read_job(&database, id)
            .unwrap()
            .unwrap();
        assert_eq!(WorkflowApplication::job_owner(&stored), owner);
        opencode.tick();
        assert_eq!(opencode.jobs.get(id).unwrap().unwrap(), stored);
    }
    codex.tick();
    assert_eq!(terminal(&codex, &run.id).await.result, Some(json!("owned")));
    assert_eq!(
        terminal(&codex, &legacy.id).await.result,
        Some(json!("legacy"))
    );
}

#[test]
fn workflow_registry_path_is_shared_with_workflow_engine() {
    let database = Path::new("/var/lib/herder/owner.db");
    assert_eq!(
        WorkflowApplication::workflow_jobs_path(database),
        database.with_extension("workflow-jobs.json")
    );
}

#[test]
fn opening_owner_exposes_builtin_block_without_persisting_or_compiling_it() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("owner.db");
    let app = WorkflowApplication::open(&db).unwrap();
    assert_eq!(
        app.blocks.get("github.waitCI").unwrap(),
        Some(github_wait_ci())
    );
    assert!(!db.with_extension("blocks.json").exists());
}

#[test]
fn block_repository_lists_typed_blocks_and_composes_github_wait_ci() {
    let directory = tempfile::tempdir().unwrap();
    let repository = BlockRepository::open(directory.path().join("blocks.json")).unwrap();
    let github = github_wait_ci();
    repository.save(github.clone()).unwrap();
    assert_eq!(
        repository.get("github.waitCI").unwrap(),
        Some(github.clone())
    );
    assert!(repository.list().unwrap()[0].signature.contains("Promise"));
    let source = compose_source(
        &[github],
        "globalThis.main = async function main() { return github.waitCI('o', 'r', 1); }",
    );
    assert!(source.contains("declare var github"), "{source}");
    validate_source(&source).unwrap();
}

#[tokio::test]
async fn workflow_run_executes_saved_block_source() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    application
        .blocks
        .save(BlockDefinition {
            name: "test.value".into(),
            signature: "test.value: number".into(),
            source: "globalThis.test = { value: 7 };".into(),
        })
        .unwrap();

    let job = application
        .start_run(
            "uses-block".into(),
            "async function main() { return test.value; }".into(),
            Value::Null,
        )
        .unwrap();
    for _ in 0..20 {
        if let Some(record) = application.jobs.get(&job.id).unwrap()
            && record.state == JobState::Completed
        {
            assert_eq!(record.result, Some(json!(7)));
            assert_eq!(record.metadata.as_ref().unwrap()["journal"], json!({}));
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("workflow did not complete using the saved block");
}

#[tokio::test]
async fn legacy_signed_finding_cannot_run_saved_javascript() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("owner.db");
    let app = WorkflowApplication::open(&db).unwrap();
    let source = "// coderabbit-fix: verified-comment-v2\nglobalThis.main = async function main() { return 'legacy javascript ran'; };";
    let (old_job, _) = app
        .jobs
        .admit(
            "workflow",
            "coderabbit-fix:github:1:31",
            None,
            Some(json!({"args":{"repo":"owner/repo","pr":17},"queued_source":source})),
            |_| false,
        )
        .unwrap();
    app.tick();
    let record = app.jobs.get(&old_job.id).unwrap().unwrap();
    assert_eq!(record.state, JobState::Failed);
    assert!(record.result.is_none());
}

#[tokio::test]
async fn verified_findings_wait_durably_for_the_active_repair() {
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("owner.db");
    let app = WorkflowApplication::open(&db).unwrap();
    let args = json!({"repo": "owner/repo", "pr": 17, "worktree": "/dedicated"});
    let admit = |app: &WorkflowApplication, comment, delivery: &str| {
        let metadata = json!({"args":args,"isolated_policy":"pin","github":{"comment_id":comment,"delivery":delivery}});
        app.jobs
            .admit(
                "workflow",
                format!("coderabbit-fix:github:1:{comment}"),
                None,
                Some(metadata),
                |_| false,
            )
            .unwrap()
            .0
    };
    let first = admit(&app, 31, "first");
    let second = admit(&app, 32, "second");
    assert_eq!(second.state, JobState::Queued);
    assert_eq!(admit(&app, 32, "fresh delivery").id, second.id);
    drop(app);

    let wait_tools = WorkflowApplication::open_jobs(&db).unwrap();
    assert_eq!(
        wait_tools.get(&second.id).unwrap().unwrap().state,
        JobState::Queued
    );
    let app = WorkflowApplication::open(&db).unwrap();
    assert_eq!(
        app.jobs.get(&second.id).unwrap().unwrap().state,
        JobState::Queued
    );
    app.tick();
    assert_eq!(
        app.jobs.get(&first.id).unwrap().unwrap().state,
        JobState::Queued
    );
    assert_eq!(
        app.jobs.get(&second.id).unwrap().unwrap().state,
        JobState::Queued
    );
    assert_eq!(app.jobs.list().unwrap().len(), 2);
}
