use super::*;

    #[test]
    fn rename_thread_sets_name_and_reads_it_back() {
        let _fixture = fixture_lock();
        let server = "import json, os, sys\nname='Before'\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']; p=r['params']\n if m == 'initialize': result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}\n elif m == 'thread/read': result={'thread':{'id':p['threadId'],'name':name}}\n elif m == 'thread/name/set': name=p['name']; result={}\n else: result={}\n print(json.dumps({'id':r['id'],'result':result}), flush=True)\n";
        let fixture = fake_control(server, Duration::from_secs(2));
        let control = &fixture.control;
        let result = control.rename_thread("thread-1", "After").unwrap();
        assert_eq!(result["previousTitle"], "Before");
        assert_eq!(result["title"], "After");
    }

    /// Codex answered the live archive of 28.12 with this error; herder called it unknown.
    #[test]
    fn a_failed_archive_carries_the_words_of_codex() {
        let _fixture = fixture_lock();
        let refusal = "failed to archive thread: Cross-device link (os error 18)";
        let answer = format!("if m == 'thread/archive': print(json.dumps({{'id':r['id'],'error':{{'code':-32600 if p['threadId']=='bad' else -32603,'message':'{refusal}'}}}}), flush=True); continue");
        let fixture = fake_control(&fixture_server(&answer), Duration::from_secs(2));
        for (id, effect) in [("thread-1", "unknown"), ("bad", "none")] {
            assert_eq!(
                fixture.control.set_thread_archived(id, true),
                Ok(json!({"ok":false,"sessionId":id,"effect":effect,"reason":refusal}))
            );
        }
        assert_eq!(
            fixture.control.set_thread_archived("thread-1", false),
            Ok(json!({"ok":true,"sessionId":"thread-1"}))
        );
    }

    #[test]
    fn delivery_snapshot_reads_exact_turns_on_the_control_connection() {
        let _fixture = fixture_lock();
        let script = fixture_server(
            "if m == 'thread/read': assert p['threadId']=='thread-1'; result={'thread':{'id':'thread-1','status':{'type':'active'},'turns':[{'id':'turn-1','status':'inProgress'}] if p['includeTurns'] else []}}",
        );
        let fixture = fake_control(&script, Duration::from_secs(2));
        let control = &fixture.control;
        let target = control.start_thread("/tmp").unwrap();
        assert_eq!(
            control.read_delivery_snapshot(&target).unwrap()["turns"][0]["id"],
            "turn-1"
        );
    }

    #[tokio::test]
    async fn starts_only_a_controller_created_thread_and_correlates_read_only_receipt() {
        let _fixture = fixture_lock();
        let transient_error = "if m == 'thread/items/list' and not globals().get('_transient_error_sent'): _transient_error_sent=True; print(json.dumps({'id':r['id'],'error':{'code':-32601,'message':'thread/items/list is not supported yet'}}), flush=True); continue";
        let fixture = fake_control(&fixture_server(transient_error), Duration::from_secs(2));
        let control = &fixture.control;
        let target = control.start_thread("/tmp").unwrap();
        assert_eq!(target.native_session_id, "thread-1");
        drop(_fixture);

        let admission = control
            .submit(
                DispatchPlan {
                    target: target.clone(),
                    mode: SendMode::Start,
                    expected_turn: None,
                },
                "hello",
                &RequestKey("request-1".into()),
            )
            .await
            .unwrap();
        assert_eq!(admission.receipt.native_id, "turn-1");
        assert_eq!(
            control
                .lookup_request(&target, &RequestKey("request-1".into()))
                .unwrap(),
            RequestReceiptLookup::Found(NativeReceipt {
                target,
                native_id: "turn-1".into(),
            })
        );
    }

    #[test]
    fn write_fence_needs_a_terminal_turn_for_the_exact_request() {
        let _fixture = fixture_lock();
        let script = "if m == 'thread/turns/list':\n  n=globals().get('checked',0); globals()['checked']=n+1\n  result={'data':[{'id':'other','status':'completed'},{'id':'turn-1','status':'inProgress' if n==0 else 'interrupted'}], 'nextCursor':None}";
        let fixture = fake_control(&fixture_server(script), Duration::from_secs(2));
        let control = &fixture.control;
        let target = control.start_thread("/tmp").unwrap();
        assert!(!control.request_finished(&target, &RequestKey("different-request".into())));
        assert!(!control.request_finished(&target, &RequestKey("request-1".into())));
        assert!(control.request_finished(&target, &RequestKey("request-1".into())));
    }

    #[test]
    fn idle_wake_reattaches_a_persisted_thread_after_owner_restart() {
        let _fixture = fixture_lock();
        let server = r#"thread={'id':'thread-existing','status':{'type':'idle'},'cwd':'/tmp','modelProvider':'openai','turns':[{'id':'prior','status':'completed'}]}
 if m == 'thread/read': result={'thread':thread}
 if m == 'thread/resume': result={'thread':thread,'modelProvider':'openai'}; globals()['resumed']=True
 if m == 'turn/start': assert globals().get('resumed') and p['clientUserMessageId']=='wake-key'"#;
        let fixture = fake_control(&fixture_server(server), Duration::from_secs(2));
        let control = &fixture.control;
        let target = SessionAddress {
            instance: control.instance().clone(),
            native_session_id: "thread-existing".into(),
        };
        let result = control.submit_with_settings(
            DispatchPlan {
                target,
                mode: SendMode::Start,
                expected_turn: None,
            },
            json!([{"type":"text","text":"wake"}]),
            &RequestKey("wake-key".into()),
            None,
        );
        assert_eq!(result.unwrap().receipt.native_id, "turn-1");
    }

    #[test]
    fn finished_unloaded_owner_thread_starts_with_a_native_receipt() {
        let _fixture = fixture_lock();
        let server = r#"thread={'id':'finished-owner-thread','status':{'type':'notLoaded'},'cwd':'/tmp','modelProvider':'openai','turns':[{'id':'finished-turn','status':'completed'}]}
 if m == 'thread/read': result={'thread':thread}
 if m == 'thread/resume': result={'thread':thread,'modelProvider':'openai'}; globals()['resumed']=True
 if m == 'turn/start': assert globals().get('resumed') and p['clientUserMessageId']=='owner-wake'"#;
        let fixture = fake_control(&fixture_server(server), Duration::from_secs(2));
        let target = SessionAddress {
            instance: fixture.control.instance().clone(),
            native_session_id: "finished-owner-thread".into(),
        };
        let result = fixture.control.submit_with_settings(
            DispatchPlan {
                target,
                mode: SendMode::Start,
                expected_turn: None,
            },
            json!([{"type":"text","text":"resume work"}]),
            &RequestKey("owner-wake".into()),
            None,
        );
        assert_eq!(result.unwrap().receipt.native_id, "turn-1");
    }

    /// The state of every Codex session whose agent finished and left: on the
    /// disk, not in the app-server's memory. A wake must still reach it.
    #[test]
    fn settings_of_an_unloaded_thread_come_from_its_record_without_loading_it() {
        let _fixture = fixture_lock();
        let server = r#"thread={'id':'thread-cold','status':{'type':'notLoaded'},'cwd':'/tmp','modelProvider':'openai','model':'gpt-x','reasoningEffort':'medium'}
 if m == 'thread/read': result={'thread':thread}
 if m == 'thread/loaded/list': result={'data':['other'],'nextCursor':None}
 assert m != 'thread/resume'"#;
        let fixture = fake_control(&fixture_server(server), Duration::from_secs(2));
        let target = SessionAddress {
            instance: fixture.control.instance().clone(),
            native_session_id: "thread-cold".into(),
        };
        let settings = fixture.control.current_settings(&target).unwrap();
        assert_eq!(settings.model.as_deref(), Some("gpt-x"));
        assert_eq!(settings.reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(settings.service_tier, None, "an unknown tier is left to the delivery policy");
    }

    /// Many sessions share one connection. A send that meets another call waits
    /// for it; only one that finds it taken all the time is refused, unsent.
    #[test]
    fn a_send_waits_for_the_call_that_holds_the_connection() {
        let _fixture = fixture_lock();
        let server = r#"if m == 'thread/read': result={'thread':{'id':'thread-1','serviceTier':'default','model':'gpt-x'}}
 if m == 'turn/steer': result={'turnId':p['expectedTurnId']}"#;
        let fixture = fake_control(&fixture_server(server), Duration::from_secs(2));
        let control = &fixture.control;
        let target = SessionAddress { instance: control.instance().clone(), native_session_id: "thread-1".into() };
        let send = || {
            control.submit_with_settings(
                DispatchPlan { target: target.clone(), mode: SendMode::Current, expected_turn: Some("turn-now".into()) },
                json!([{"type":"text","text":"letter"}]),
                &RequestKey("letter-1".into()),
                None,
            )
        };
        let while_held = |work: &(dyn Fn() + Sync)| {
            let held = control.state.lock().unwrap();
            std::thread::scope(|scope| {
                let sending = scope.spawn(work);
                std::thread::sleep(Duration::from_millis(60));
                drop(held);
                sending.join().unwrap();
            });
        };
        while_held(&|| assert_eq!(control.current_settings(&target).unwrap().model.as_deref(), Some("gpt-x")));
        while_held(&|| assert_eq!(send().unwrap().receipt.native_id, "turn-now"));

        let _held = control.state.lock().unwrap();
        std::thread::scope(|scope| {
            let refused = scope.spawn(send).join().unwrap();
            assert!(matches!(refused, Err(SubmitError::DefinitelyNotSent { .. })), "{refused:?}");
        });
    }

    #[tokio::test]
    async fn queue_is_rejected_before_native_submission() {
        let _fixture = fixture_lock();
        let fixture = fake_control(&fixture_server(""), Duration::from_secs(2));
        let control = &fixture.control;
        drop(_fixture);
        let error = control
            .submit(
                DispatchPlan {
                    target: SessionAddress {
                        instance: control.instance().clone(),
                        native_session_id: "thread-existing".into(),
                    },
                    mode: SendMode::Queue,
                    expected_turn: None,
                },
                "hello",
                &RequestKey("request-2".into()),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, SubmitError::DefinitelyNotSent { .. }));
    }

    #[test]
    fn idle_wait_reads_turns_separately_from_thread_metadata() {
        let _fixture = fixture_lock();
        let body = "import json, os, sys\nfor line in sys.stdin:\n r=json.loads(line)\n if 'id' not in r: continue\n m=r['method']; p=r['params']\n if m == 'initialize': result={'codexHome':os.path.realpath(os.environ['CODEX_HOME'])}\n elif m == 'thread/read':\n  assert p['includeTurns'] is False\n  result={'thread':{'id':p['threadId'],'status':{'type':'active'}}}\n elif m == 'thread/turns/list': result={'data':[], 'nextCursor':None}\n else: result={}\n print(json.dumps({'id':r['id'],'result':result}), flush=True)";
        let fixture = fake_control(body, Duration::from_secs(2));
        let control = &fixture.control;
        let target = SessionAddress {
            instance: control.instance().clone(),
            native_session_id: "thread-empty".into(),
        };
        control.wait_for_idle(&target).unwrap();
    }

    #[tokio::test]
    async fn disconnect_after_send_is_unknown_and_submission_is_not_retried() {
        let _fixture = fixture_lock();
        let barrier = crate::adapters::codex::connection::test_fixture::RpcBarrier::new();
        let body = format!(
            "{}{}",
            barrier.python_prelude(),
            fixture_server(
                "with open(os.path.join(os.environ['CODEX_HOME'],'methods'),'a') as f: f.write(m+'\\n')\n if m == 'turn/start': barrier.sendall((json.dumps(r)+'\\n').encode()); assert barrier.recv(1)==b'R'; sys.exit(0)"
            )
        );
        let fixture = fake_control(&body, Duration::from_secs(2));
        let control = &fixture.control;
        let target = control.start_thread("/tmp").unwrap();
        let worker = barrier.accept().release_in_background();
        drop(_fixture);
        let result = control
            .submit(
                DispatchPlan {
                    target,
                    mode: SendMode::Start,
                    expected_turn: None,
                },
                "hello",
                &RequestKey("request-3".into()),
            )
            .await;
        let observed = worker.finish();
        assert_eq!(observed["method"], "turn/start");
        assert_eq!(observed["id"], 3);
        assert!(matches!(
            result,
            Err(SubmitError::OutcomeUnknown { reason, .. }) if reason.contains("disconnected after request 3")
        ));
        let methods = fs::read_to_string(fixture.root.path().join("home/methods")).unwrap();
        assert_eq!(
            methods.lines().collect::<Vec<_>>(),
            ["initialize", "thread/start", "turn/start"]
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn attached(name: &str, mime_type: &str) -> [crate::domain::attachment::InlineAttachment; 1] {
        [crate::domain::attachment::InlineAttachment { name: name.into(), mime_type: mime_type.into(), data_base64: "iVBORw0KGgo=".into() }]
    }

    /// Submits through the same port as a delivery; the server answers only the exact `input`.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn send_payload(input: &str, mode: SendMode, files: &[crate::domain::attachment::InlineAttachment]) -> Result<String, SubmitError> {
        use crate::application::scoped_stop::BoundedNativeHandoff;
        let _fixture = fixture_lock();
        let fixture = fake_control(&fixture_server(&format!("if m in ('turn/start','turn/steer'): assert p['input'] == {input}")), Duration::from_secs(2));
        let target = fixture.control.start_thread("/tmp").unwrap();
        let expected_turn = (mode == SendMode::Current).then(|| "turn-1".to_owned());
        fixture.control
            .submit_bounded_payload(DispatchPlan { target, mode, expected_turn }, crate::domain::adapter::SendPayload::new("look", files).unwrap(), &RequestKey("request-1".into()))
            .map(|admission| admission.receipt.native_id)
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn a_picture_reaches_codex_in_a_new_and_in_a_running_turn() {
        let input = "[{'type':'text','text':'look'},{'type':'image','url':'data:image/png;base64,iVBORw0KGgo='}]";
        for mode in [SendMode::Start, SendMode::Current] {
            assert_eq!(send_payload(input, mode, &attached("shot.png", "image/png")).unwrap(), "turn-1");
        }
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn a_send_without_files_is_the_same_request_as_before() {
        assert_eq!(send_payload("[{'type':'text','text':'look'}]", SendMode::Start, &[]).unwrap(), "turn-1");
    }

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn what_codex_cannot_look_at_is_refused_before_the_send() {
        for (name, mime) in [("notes.txt", "text/plain"), ("photo.heic", "image/heic")] {
            let refused = send_payload("'nothing is sent'", SendMode::Start, &attached(name, mime)).unwrap_err();
            assert!(matches!(refused, SubmitError::DefinitelyNotSent { reason } if reason == "Codex accepts PNG, JPEG, WebP and GIF pictures only"), "{name}");
        }
    }
