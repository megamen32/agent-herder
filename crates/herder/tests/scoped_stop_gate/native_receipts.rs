use super::*;

#[test]
fn fresh_create_deliver_receipt_stop_interrupt_unknown_and_next_denied() {
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("i", "k", &p);
    let a = address();
    let b = binding(&a, "i", "k");
    let calls = Arc::new(AtomicUsize::new(0));
    let control = Control {
        calls: calls.clone(),
        db: f.db.clone(),
        ready: None,
        proceed: None,
    };
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "t")
            .unwrap()
    );
    assert!(matches!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                p.clone(),
                "message",
                "t",
                &control
            )
            .unwrap(),
        DurableDispatch::Admitted(_)
    ));
    let w = Writer::open_file(&f.db).unwrap();
    assert_eq!(
        w.load_native_receipt(&b).unwrap(),
        herder::application::reconcile::StoredReceipt::Found(NativeReceipt {
            target: a.clone(),
            native_id: "turn-1".into()
        })
    );
    drop(w);
    let interrupt = Interrupt {
        calls: AtomicUsize::new(0),
        lost: true,
    };
    assert_eq!(
        f.authority()
            .stop_session_and_interrupt(&identity(), &grants(), &b, "stop", "t", &interrupt)
            .unwrap(),
        herder::application::scoped_stop::InterruptDisposition::InterruptUnknown
    );
    assert_eq!(interrupt.calls.load(Ordering::SeqCst), 1);
    assert_eq!(
        f.authority()
            .stop_session_and_interrupt(&identity(), &grants(), &b, "stop", "t", &interrupt)
            .unwrap(),
        herder::application::scoped_stop::InterruptDisposition::InterruptUnknown
    );
    assert_eq!(interrupt.calls.load(Ordering::SeqCst), 1);
    f.prepare("next", "key-next", &p);
    let next = binding(&a, "next", "key-next");
    assert!(
        !f.authority()
            .claim(&identity(), &grants(), &next, "scope-1", &p, "message", "t")
            .unwrap()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
#[ignore = "starts real isolated Codex and the loopback test-model fixture"]
fn real_codex_fresh_create_deliver_native_read_stop_next_denied() {
    use herder::adapters::codex::{
        connection::{CodexConnection, CodexInstance},
        control::RequestReceiptLookup,
        create::CodexCreateControl,
    };
    use std::{
        io::{BufRead, BufReader},
        process::{Child, Command, Stdio},
        time::Duration,
    };
    struct Cleanup(Child);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let f = Fixture::new();
    let fixture =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/native/test-model-server.py");
    let mut model = Command::new("/usr/bin/python3")
        .arg(fixture)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(model.stdout.take().unwrap());
    let mut port = String::new();
    stdout.read_line(&mut port).unwrap();
    let port: u16 = port.trim().parse().unwrap();
    let _model = Cleanup(model);
    // The proxy forwards the request to the shared model, then holds its
    // response behind a channel so the real native turn stays in progress.
    // No sleeps or real provider credentials are involved.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let proxy_port = listener.local_addr().unwrap().port();
    let (proxy_ready_tx, proxy_ready_rx) = mpsc::sync_channel(0);
    let (proxy_release_tx, proxy_release_rx) = mpsc::sync_channel(0);
    let proxy = std::thread::spawn(move || {
        use std::io::{BufRead, Read, Write};
        let (mut client, _) = listener.accept().unwrap();
        client
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut head = String::new();
        loop {
            let mut line = String::new();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            head.push_str(&line);
            if line == "\r\n" {
                break;
            }
        }
        let length: usize = head
            .lines()
            .find_map(|line| {
                line.split_once(':')
                    .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, value)| value.trim().parse().ok())
            })
            .expect("content-length");
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        let mut upstream = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        upstream
            .set_read_timeout(Some(Duration::from_secs(15)))
            .unwrap();
        let mut lines = head.lines();
        let request = lines.next().unwrap();
        write!(upstream, "{request}\r\n").unwrap();
        for line in lines {
            if line.is_empty() || line.to_ascii_lowercase().starts_with("connection:") {
                continue;
            }
            write!(upstream, "{line}\r\n").unwrap();
        }
        upstream.write_all(b"Connection: close\r\n\r\n").unwrap();
        upstream.write_all(&body).unwrap();
        let mut response = Vec::new();
        upstream.read_to_end(&mut response).unwrap();
        proxy_ready_tx.send(()).unwrap();
        let _ = proxy_release_rx.recv();
        let _ = client.write_all(&response);
    });
    let home = f.root.join("codex-home");
    fs::create_dir(&home).unwrap();
    fs::write(home.join("config.toml"),format!("model = \"herder-test\"\nmodel_provider = \"fixture\"\n[model_providers.fixture]\nname = \"fixture\"\nbase_url = \"http://127.0.0.1:{proxy_port}/v1\"\nwire_api = \"responses\"\nexperimental_bearer_token = \"fixture-only\"\n")).unwrap();
    let instance = address().instance;
    let native_instance = CodexInstance {
        instance_id: instance.instance_id.clone(),
        executable: PathBuf::from(std::env::var("HERDER_TEST_CODEX_BIN").unwrap()),
        code_home: home,
        cwd: f.root.clone(),
        socket_path: None,
    };
    let control = CodexCreateControl::open(
        native_instance.clone(),
        instance.clone(),
        Duration::from_secs(15),
    )
    .unwrap();
    assert_eq!(
        f.authority()
            .create_fresh_root(
                &identity(),
                &grants(),
                &control,
                &Issuer,
                &Generation,
                CreateRequest {
                    intent_id: "create",
                    task_id: "create-task",
                    request_key: "create-key",
                    specification: "isolated",
                    now: "now",
                    retain_until: "later"
                }
            )
            .unwrap(),
        CreateResult::Created(SessionRef("issued".into()))
    );
    use herder::application::target::SessionRegistry;
    let writer = Writer::open_file(&f.db).unwrap();
    let native = writer
        .resolve(&SessionRef("issued".into()))
        .unwrap()
        .unwrap();
    drop(writer);
    let p = DispatchPlan {
        target: native.clone(),
        mode: SendMode::Start,
        expected_turn: None,
    };
    f.prepare("live", "unique-live-key", &p);
    let b = binding(&native, "live", "unique-live-key");
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "now")
            .unwrap()
    );
    let received = f
        .authority()
        .handoff(
            &identity(),
            &grants(),
            &b,
            "scope-1",
            p.clone(),
            "message",
            "now",
            control.native_control(),
        )
        .unwrap();
    let DurableDispatch::Admitted(receipt) = received else {
        panic!("native admission not confirmed: {received:?}")
    };
    proxy_ready_rx
        .recv_timeout(Duration::from_secs(15))
        .expect("model request did not reach fixture");
    let w = Writer::open_file(&f.db).unwrap();
    assert_eq!(
        w.load_native_receipt(&b).unwrap(),
        herder::application::reconcile::StoredReceipt::Found(receipt.clone())
    );
    drop(w);
    let mut matched = false;
    for _ in 0..50 {
        if let Ok(RequestReceiptLookup::Found(r)) = control
            .native_control()
            .lookup_request(&native, &RequestKey("unique-live-key".into()))
        {
            assert_eq!(r, receipt);
            matched = true;
            break;
        }
    }
    assert!(matched, "native receipt was not independently readable");
    use std::io::{Read, Write};
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let mut contacted = false;
    while std::time::Instant::now() < deadline {
        let mut stats = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stats
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stats
            .write_all(b"GET /_stats HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut response = String::new();
        stats.read_to_string(&mut response).unwrap();
        let (_, body) = response.split_once("\r\n\r\n").unwrap();
        if serde_json::from_str::<serde_json::Value>(body).unwrap()["requests"]
            .as_u64()
            .unwrap()
            >= 1
        {
            contacted = true;
            break;
        }
    }
    assert!(contacted, "test model was not contacted");
    assert_eq!(
        f.authority()
            .stop_session_and_interrupt(
                &identity(),
                &grants(),
                &b,
                "manual",
                "now",
                control.native_control()
            )
            .unwrap(),
        herder::application::scoped_stop::InterruptDisposition::InterruptAcknowledged
    );
    let _ = proxy_release_tx.send(());
    proxy.join().unwrap();
    drop(control);
    // Read the same turn from a reopened native profile; acknowledgement alone
    // is not evidence that the native turn actually stopped.
    let mut independent = CodexConnection::open(native_instance).unwrap();
    independent.request("initialize", serde_json::json!({"clientInfo":{"name":"herder-stop-readback","version":"1"},"capabilities":{"experimentalApi":true}}), Duration::from_secs(15)).unwrap();
    independent
        .notify("initialized", serde_json::json!({}))
        .unwrap();
    let readback = independent
        .request(
            "thread/read",
            serde_json::json!({"threadId":native.native_session_id,"includeTurns":true}),
            Duration::from_secs(15),
        )
        .unwrap();
    let turns = readback["thread"]["turns"]
        .as_array()
        .expect("native turns");
    assert!(
        turns
            .iter()
            .any(|turn| turn["id"] == receipt.native_id && turn["status"] == "interrupted"),
        "native interrupt not confirmed: {readback}"
    );
    f.prepare("after", "after-key", &p);
    let next = binding(&native, "after", "after-key");
    assert!(
        !f.authority()
            .claim(
                &identity(),
                &grants(),
                &next,
                "scope-1",
                &p,
                "message",
                "now"
            )
            .unwrap()
    );
    println!(
        "scoped-native-proof session_ref=issued scope_generation=scope-1 native_thread={} native_turn={} model=loopback-fixture readback=interrupted next_claim=denied",
        native.native_session_id, receipt.native_id
    );
}

#[test]
fn file_writer_preserves_fake_admission_receipt_across_reopen() {
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("i", "k", &p);
    let a = address();
    let b = binding(&a, "i", "k");
    let calls = Arc::new(AtomicUsize::new(0));
    let control = Control {
        calls: calls.clone(),
        db: f.db.clone(),
        ready: None,
        proceed: None,
    };
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "now")
            .unwrap()
    );
    let result = f
        .authority()
        .handoff(
            &identity(),
            &grants(),
            &b,
            "scope-1",
            p.clone(),
            "message",
            "now",
            &control,
        )
        .unwrap();
    let DurableDispatch::Admitted(receipt) = result else {
        panic!("expected admission")
    };
    let reopened = Writer::open_file(&f.db).unwrap();
    assert_eq!(
        reopened.load_native_receipt(&b).unwrap(),
        herder::application::reconcile::StoredReceipt::Found(receipt)
    );
    drop(reopened);
    assert!(
        !f.authority()
            .claim(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                &p,
                "message",
                "again"
            )
            .unwrap()
    );
    assert_eq!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                p,
                "message",
                "again",
                &control
            )
            .unwrap(),
        DurableDispatch::NotClaimed
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

struct CrashControl;

impl BoundedNativeHandoff for CrashControl {
    fn submit_bounded(
        &self,
        _: DispatchPlan,
        _: &str,
        _: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        use std::io::Write;
        println!("POSSIBLE_NATIVE_HANDOFF");
        std::io::stdout().flush().unwrap();
        std::process::exit(77)
    }
}

#[test]
fn scoped_crash_child() {
    let Some(db) = std::env::var_os("HERDER_SCOPED_CRASH_DB") else {
        return;
    };
    let gate = std::env::var_os("HERDER_SCOPED_CRASH_GATE").unwrap();
    let a = address();
    let b = binding(&a, "i", "k");
    let _ = ScopedAuthority::new(db.into(), gate.into(), "authority-1".into())
        .unwrap()
        .handoff(
            &identity(),
            &grants(),
            &b,
            "scope-1",
            plan(),
            "message",
            "now",
            &CrashControl,
        );
    panic!("crash control returned");
}

#[test]
fn fenced_file_writer_recovers_interrupted_fake_submit_without_resending() {
    use std::process::{Command, Stdio};
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("i", "k", &p);
    let a = address();
    let b = binding(&a, "i", "k");
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "now")
            .unwrap()
    );
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "native_receipts::scoped_crash_child",
            "--nocapture",
        ])
        .env("HERDER_SCOPED_CRASH_DB", &f.db)
        .env("HERDER_SCOPED_CRASH_GATE", &f.gate)
        .stdout(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(child.status.code(), Some(77));
    assert!(String::from_utf8_lossy(&child.stdout).contains("POSSIBLE_NATIVE_HANDOFF"));
    let before_recovery_calls = Arc::new(AtomicUsize::new(0));
    let before_recovery = Control {
        calls: before_recovery_calls.clone(),
        db: f.db.clone(),
        ready: None,
        proceed: None,
    };
    assert_eq!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                p.clone(),
                "message",
                "before-recovery",
                &before_recovery
            )
            .unwrap(),
        DurableDispatch::NotClaimed
    );
    assert_eq!(before_recovery_calls.load(Ordering::SeqCst), 0);
    let mut reopened = Writer::open_file(&f.db).unwrap();
    assert_eq!(
        reopened.recover_missing_receipt("i", "restart").unwrap(),
        herder::application::reconcile::MissingReceiptRecovery::Unknown
    );
    assert_eq!(
        reopened.load_native_receipt(&b).unwrap(),
        herder::application::reconcile::StoredReceipt::Unknown
    );
    drop(reopened);
    let calls = Arc::new(AtomicUsize::new(0));
    let control = Control {
        calls: calls.clone(),
        db: f.db.clone(),
        ready: None,
        proceed: None,
    };
    assert!(
        !f.authority()
            .claim(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                &p,
                "message",
                "retry"
            )
            .unwrap()
    );
    assert_eq!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                p,
                "message",
                "retry",
                &control
            )
            .unwrap(),
        DurableDispatch::NotClaimed
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}
