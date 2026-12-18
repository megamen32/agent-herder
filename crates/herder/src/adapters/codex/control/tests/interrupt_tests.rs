use super::*;

    #[test]
    fn interrupt_does_not_send_after_status_page_timeout() {
        let _fixture = fixture_lock();
        let barrier = crate::adapters::codex::connection::test_fixture::RpcBarrier::new();
        let script = format!(
            "{}{}",
            barrier.python_prelude(),
            r#"import json, os, sys
count=0
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r: continue
 m=r['method']
 with open(os.path.join(os.environ['CODEX_HOME'],'requests'),'a') as f: f.write(json.dumps(r)+'\n')
 if m == 'initialize': result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}
 elif m == 'thread/turns/list':
  count+=1
  if count == 1:
   assert barrier.recv(1)==b'R'
  result={'data':[], 'nextCursor':'page-'+str(count+1)}
 else: result={}
 print(json.dumps({'id':r['id'],'result':result}),flush=True)
"#
        );
        let fixture = fake_control(&script, Duration::from_millis(150));
        let control = &fixture.control;
        let mut peer = barrier.accept();
        let started = Instant::now();
        let result =
            control.interrupt_exact(&interrupt_target(control, "thread-exact"), "turn-exact");
        let elapsed = started.elapsed();
        // A valid timeout may happen before any status page reaches the fake.
        // Release without waiting for a particular page, then fence stdin so the
        // request log proves that no interrupt was queued behind a late page.
        peer.release().unwrap();
        let fence = control
            .state
            .lock()
            .unwrap()
            .connection
            .request("fixture/fence", json!({}), Duration::from_secs(2))
            .unwrap();
        assert_eq!(fence, json!({}));
        assert!(
            matches!(result, InterruptOutcome::DefinitelyNotSent { .. }),
            "{result:?}"
        );
        assert!(elapsed < Duration::from_millis(500), "{elapsed:?}");
        let requests: Vec<Value> = fs::read_to_string(fixture.root.path().join("home/requests"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(requests.len() >= 2, "{requests:?}");
        assert_eq!(requests.first().unwrap()["method"], "initialize");
        assert_eq!(requests.last().unwrap()["method"], "fixture/fence");
        let pages = &requests[1..requests.len() - 1];
        assert!(pages.len() <= 1, "{requests:?}");
        for page in pages {
            assert_eq!(page["method"], "thread/turns/list");
            assert_eq!(page["params"]["cursor"], Value::Null);
        }
    }

    #[test]
    fn busy_control_does_not_wait_unbounded_for_interrupt() {
        let _fixture = fixture_lock();
        let fixture = std::sync::Arc::new(fake_control(
            &fixture_server(
                "with open(os.path.join(os.environ['CODEX_HOME'],'methods'),'a') as f: f.write(m+'\\n')",
            ),
            Duration::from_millis(100),
        ));
        let target = SessionAddress {
            instance: fixture.control.instance.clone(),
            native_session_id: "thread-exact".into(),
        };
        let guard = fixture.control.state.lock().unwrap();
        let child = fixture.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            tx.send(child.control.interrupt_exact(&target, "turn-exact"))
                .unwrap();
        });
        let result = rx.recv_timeout(Duration::from_millis(500));
        drop(guard);
        worker.join().unwrap();
        assert!(
            matches!(result, Ok(InterruptOutcome::DefinitelyNotSent { .. })),
            "busy interrupt must not wait or send: {result:?}"
        );
        let methods = fs::read_to_string(fixture.root.path().join("home/methods")).unwrap();
        assert_eq!(methods.lines().collect::<Vec<_>>(), ["initialize"]);
    }

    #[test]
    fn busy_control_does_not_wait_unbounded_for_create() {
        let _fixture = fixture_lock();
        let fixture = std::sync::Arc::new(fake_control(
            &fixture_server(
                "with open(os.path.join(os.environ['CODEX_HOME'],'methods'),'a') as f: f.write(m+'\\n')",
            ),
            Duration::from_millis(100),
        ));
        let guard = fixture.control.state.lock().unwrap();
        let child = fixture.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            tx.send(child.control.start_thread("/tmp")).unwrap();
        });
        let result = rx.recv_timeout(Duration::from_millis(500));
        drop(guard);
        worker.join().unwrap();
        assert!(
            matches!(result, Ok(Err(SubmitError::DefinitelyNotSent { .. }))),
            "busy connection must reject without waiting or sending: {result:?}"
        );
        let methods = fs::read_to_string(fixture.root.path().join("home/methods")).unwrap();
        assert_eq!(methods.lines().collect::<Vec<_>>(), ["initialize"]);
    }

    #[test]
    fn interrupts_only_the_exact_active_turn() {
        let _fixture = fixture_lock();
        let fixture = fake_control(&interrupt_server("interrupted"), Duration::from_secs(2));
        let control = &fixture.control;
        assert_eq!(
            control.interrupt_exact(&interrupt_target(control, "thread-exact"), "turn-exact"),
            InterruptOutcome::Interrupted
        );
    }

    #[test]
    fn wrong_instance_and_stale_turn_are_refused_before_interrupt() {
        let _fixture = fixture_lock();
        let fixture = fake_control(&interrupt_server("completed"), Duration::from_secs(2));
        let control = &fixture.control;
        let mut wrong_instance = interrupt_target(control, "thread-exact");
        wrong_instance.instance.instance_id = "other-profile".into();
        assert!(matches!(
            control.interrupt_exact(&wrong_instance, "turn-exact"),
            InterruptOutcome::DefinitelyNotSent { .. }
        ));
        assert!(matches!(
            control.interrupt_exact(&interrupt_target(control, "thread-exact"), "stale-turn"),
            InterruptOutcome::DefinitelyNotSent { .. }
        ));
    }

    #[test]
    fn timeout_reads_back_exact_turn_without_repeating_interrupt() {
        let _fixture = fixture_lock();
        let fixture = fake_control(&interrupt_server("interrupted"), Duration::from_millis(100));
        let control = &fixture.control;
        assert_eq!(
            control.interrupt_exact(&interrupt_target(control, "thread-exact"), "turn-exact"),
            InterruptOutcome::Interrupted
        );
    }

    #[test]
    fn timeout_with_still_running_exact_turn_remains_unknown() {
        let _fixture = fixture_lock();
        let fixture = fake_control(&interrupt_server("inProgress"), Duration::from_millis(100));
        let control = &fixture.control;
        assert!(matches!(
            control.interrupt_exact(&interrupt_target(control, "thread-exact"), "turn-exact"),
            InterruptOutcome::OutcomeUnknown { .. }
        ));
    }
