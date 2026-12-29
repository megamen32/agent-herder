use super::*;

    #[cfg(unix)]
    #[test]
    fn cached_binding_does_not_survive_a_route_destination_change() {
        let dir = std::env::temp_dir().join(format!("herder-route-change-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tabs = dir.join("tabs.json");
        let old = ChatRoute {
            project: true,
            browser_id: "old-browser".into(),
            ..route()
        };
        remember_route(&tabs, "session_tg", "telegram", &old).unwrap();
        let sender = BrowserChatSender {
            mcp: Fake::new(vec![""]),
            routes: BTreeMap::from([(
                "telegram".to_owned(),
                ChatRoute {
                    project: true,
                    ..route()
                },
            )]),
            tab_file: Some(tabs),
        };
        assert_eq!(
            sender.resolve_route("session_tg").unwrap_err().code,
            "cloud_sender_unreachable"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn composer_state_reads_drafts_as_busy() {
        let state = |value: Value| read_composer(&json!({"result":{"value":value}}));
        assert_eq!(state(json!({"found":true,"text":"\n"})), Composer::Empty);
        assert_eq!(
            state(json!({"found":true,"text":"draft\n"})),
            Composer::Busy("draft".into())
        );
        assert_eq!(state(json!({"found":false,"text":""})), Composer::Missing);
        assert_eq!(read_composer(&json!({})), Composer::Missing);
    }

    #[test]
    fn lines_become_shift_enter_and_the_message_ends_with_one_send() {
        use Keystroke::*;
        assert_eq!(
            keystrokes("done\r\n\nevidence: {}\n"),
            vec![
                Type("done".into()),
                NewLine,
                NewLine,
                Type("evidence: {}".into()),
                Send
            ]
        );
        assert_eq!(keystrokes("one"), vec![Type("one".into()), Send]);
    }

    #[test]
    fn keystroke_calls_carry_the_lease_and_shift_only_for_new_lines() {
        let lease = Lease {
            browser_id: "b".into(),
            tab_id: 3,
            lease_id: "l".into(),
        };
        let (tool, args) = keystroke_call(&lease, &Keystroke::Type("hi".into()), Some("#c"));
        assert_eq!(tool, "browser_type");
        assert_eq!(
            args,
            json!({"browserId":"b","tabId":3,"leaseId":"l","text":"hi","selector":"#c"})
        );
        let (_, newline) = keystroke_call(&lease, &Keystroke::NewLine, None);
        assert_eq!(newline["modifiers"], 8);
        let (tool, send) = keystroke_call(&lease, &Keystroke::Send, None);
        assert_eq!((tool, send.get("modifiers")), ("browser_key", None));
    }

    #[test]
    fn responses_parse_from_json_and_event_streams() {
        let json_body =
            r#"{"jsonrpc":"2.0","id":1,"result":{"structuredContent":{"leaseId":"l"}}}"#;
        assert_eq!(parse_tool_response(json_body).unwrap()["leaseId"], "l");
        let sse = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"{\\\"typed\\\":true}\"}]}}\n\n";
        assert_eq!(parse_tool_response(sse).unwrap()["typed"], true);
        let lost = r#"{"result":{"structuredContent":{"error":{"code":"LEASE_LOST"}}}}"#;
        assert_eq!(parse_tool_response(lost).unwrap_err().message, "LEASE_LOST");
        let rpc = r#"{"error":{"code":-32602,"message":"bad args"}}"#;
        assert_eq!(
            parse_tool_response(rpc).unwrap_err().code,
            "browser_chat_rpc_error"
        );
        assert!(parse_tool_response("<html>").is_err());
    }

    #[test]
    fn a_created_tab_carries_its_lease() {
        let created = json!({"tab":{"id":9},"lease":{"leaseId":"l","fence":1}});
        assert_eq!(
            created_lease(&created, "b"),
            Some(Lease {
                browser_id: "b".into(),
                tab_id: 9,
                lease_id: "l".into()
            })
        );
        assert_eq!(created_lease(&json!({"tabId":9,"leaseId":"l"}), "b"), None);
    }

    #[test]
    fn the_plan_lifts_a_draft_out_of_herders_tab() {
        assert_eq!(plan(Composer::Empty), Plan::Send);
        assert_eq!(
            plan(Composer::Busy("mine".into())),
            Plan::PreserveDraft("mine".into())
        );
        assert_eq!(
            plan(Composer::Missing),
            Plan::Fail("browser_chat_composer_missing")
        );
    }

    #[test]
    fn delivery_types_in_herders_own_tab_and_releases_it() {
        let fake = Fake::new(vec!["", "", "hello\n\nworld", ""]);
        let (tab, receipt) = deliver(
            &fake,
            &route(),
            "session_x",
            "hello\nworld",
            Some(6),
            &|_| {},
        );
        let receipt = receipt.unwrap();
        assert_eq!(tab, Some(6));
        assert_eq!(receipt["session_id"], "session_x");
        assert_eq!(receipt["tab_id"], 6);
        assert_eq!(
            fake.tools(),
            vec![
                "browser_tabs",
                "browser_tab_claim",
                "browser_evaluate",
                "browser_evaluate",
                "browser_type",
                "browser_key",
                "browser_type",
                "browser_evaluate",
                "browser_key",
                "browser_evaluate",
                "browser_evaluate",
                "browser_tab_release"
            ]
        );
        let calls = fake.calls.borrow();
        assert!(calls[4].1.get("selector").is_some());
        assert!(calls[6].1.get("selector").is_none());
        assert_eq!(calls[1].1["owner"], tab_owner(&route()));
        drop(calls);
        assert!(
            !fake.touched(4),
            "the owner's tab is never claimed or typed in"
        );
    }

    #[test]
    fn without_its_own_tab_herder_opens_one_in_the_background_and_keeps_it() {
        for (fake, remembered) in [
            (Fake::new(vec![""]), None),
            (Fake::fresh(vec![""]), Some(6)),
        ] {
            let (tab, receipt) = deliver(&fake, &route(), "session_x", "done", remembered, &|_| {});
            assert_eq!(receipt.unwrap()["tab_id"], 9);
            assert_eq!(tab, Some(9));
            let created = fake.calls.borrow()[1].1.clone();
            assert_eq!(
                (created["action"].as_str(), created["active"].as_bool()),
                (Some("create"), Some(false))
            );
            assert_eq!(typed(&fake.calls_on(9, "browser_type")), vec!["done"]);
            assert_eq!(fake.calls_on(9, "browser_tab_release").len(), 1);
            assert!(
                fake.calls_on(9, "browser_tabs").is_empty(),
                "the tab stays open"
            );
            assert!(!fake.touched(4));
            assert!(!fake.touched(6));
        }
    }

    #[test]
    fn a_draft_that_follows_into_herders_tab_is_put_back() {
        // own tab: the draft at planning, then empty after clearing and once sent
        let fake = Fake::new(vec!["line one\nline two", "line one\nline two", "", ""]);
        let (_, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        outcome.unwrap();
        let types = fake.calls_on(6, "browser_type");
        assert_eq!(types[0]["clear"], true);
        assert_eq!(typed(&types), vec!["", "done", "line one", "line two"]);
        let keys = fake.calls_on(6, "browser_key");
        assert_eq!(
            keys.len(),
            2,
            "one send, one Shift+Enter in the restored draft"
        );
        assert_eq!(keys[1]["modifiers"], 8);
        assert!(!fake.touched(4));
    }

    #[test]
    fn a_failed_keystroke_still_releases_the_lease_and_keeps_the_tab() {
        let mut fake = Fake::new(vec![""]);
        fake.fail = Some("browser_type");
        let (tab, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        assert!(outcome.is_err());
        assert_eq!(tab, Some(6));
        assert_eq!(fake.calls_on(6, "browser_tab_release").len(), 1);
    }

    #[test]
    fn composer_timeout_releases_the_lease_and_keeps_the_tab() {
        let fake = Fake::new(vec!["<missing>"]);
        let (tab, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        assert!(outcome.is_err());
        assert_eq!(tab, Some(6));
        assert_eq!(fake.calls_on(6, "browser_tab_release").len(), 1);
    }

    #[test]
    fn release_failure_does_not_change_successful_delivery() {
        let mut fake = Fake::new(vec![""]);
        fake.fail = Some("browser_tab_release");
        let (tab, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        assert_eq!(tab, Some(6));
        assert!(outcome.is_ok());
        assert_eq!(fake.calls_on(6, "browser_key").len(), 1);
    }

    #[test]
    fn failures_before_typing_may_retry_and_typing_failures_stay_unknown() {
        let mut fake = Fake::new(vec![""]);
        fake.fail = Some("browser_tab_claim");
        let (tab, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        assert_eq!(tab, Some(6));
        assert_eq!(outcome.unwrap_err().code, "cloud_sender_unreachable");
        let mut fake = Fake::new(vec![""]);
        fake.fail = Some("browser_type");
        let (_, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        assert_eq!(outcome.unwrap_err().code, "browser_chat_tool_error");
    }

    #[test]
    fn herders_tab_is_awaited_while_it_reloads() {
        let fake = Fake::new(vec!["<missing>", "", ""]);
        let (_, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {});
        outcome.unwrap();
        assert_eq!(typed(&fake.calls_on(6, "browser_type")), vec!["done"]);
    }

    #[test]
    fn a_message_left_in_the_composer_is_unconfirmed() {
        let fake = Fake::new(vec!["", "", "done"]);
        let polls = RefCell::new(0);
        let (_, outcome) = deliver(&fake, &route(), "session_x", "done", Some(6), &|_| {
            *polls.borrow_mut() += 1
        });
        assert_eq!(outcome.unwrap_err().code, "browser_chat_send_unconfirmed");
        assert_eq!(*polls.borrow(), SENT_POLLS);
    }

    #[cfg(unix)]
    #[test]
    fn the_sender_remembers_its_tab_between_deliveries() {
        let dir = std::env::temp_dir().join(format!("herder-tabs-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tabs.json");
        let _ = std::fs::remove_file(&file);
        let sender = BrowserChatSender {
            mcp: Fake::fresh(vec![""]),
            routes: BTreeMap::from([("session_a".to_owned(), route())]),
            tab_file: Some(file.clone()),
        };
        sender.send_message("session_a", "m", "k").unwrap();
        assert_eq!(
            read_tab_memory(&file),
            BTreeMap::from([(
                tab_key(&route()),
                TabMemory {
                    tab_id: 9,
                    owner: tab_owner(&route()),
                    browser_id: route().browser_id
                }
            )])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn concurrent_deliveries_merge_tab_memory_instead_of_losing_a_route() {
        let dir = std::env::temp_dir().join(format!(
            "herder-tabs-race-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("tabs.json");
        let first = ChatRoute {
            browser_id: "browser-a".into(),
            url_prefix: "https://claude.ai/code/project/a".into(),
            ..route()
        };
        let second = ChatRoute {
            browser_id: "browser-b".into(),
            url_prefix: "https://claude.ai/code/project/b".into(),
            ..route()
        };
        let sender = Arc::new(BrowserChatSender {
            mcp: ConcurrentFake::new(),
            routes: BTreeMap::from([
                ("session_a".to_owned(), first.clone()),
                ("session_b".to_owned(), second.clone()),
            ]),
            tab_file: Some(file.clone()),
        });

        std::thread::scope(|scope| {
            let first_sender = Arc::clone(&sender);
            let first = scope.spawn(move || first_sender.send_message("session_a", "a", "a"));
            let second_sender = Arc::clone(&sender);
            let second = scope.spawn(move || second_sender.send_message("session_b", "b", "b"));
            first.join().unwrap().unwrap();
            second.join().unwrap().unwrap();
        });

        let memory = read_tab_memory(&file);
        assert_eq!(memory.len(), 2);
        assert!(memory.contains_key(&tab_key(&first)));
        assert!(memory.contains_key(&tab_key(&second)));
        assert_eq!(
            memory
                .values()
                .map(|tab| tab.tab_id)
                .collect::<std::collections::BTreeSet<_>>(),
            std::collections::BTreeSet::from([9, 10])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unrouted_sessions_fail_loudly_instead_of_falling_through() {
        let sender = BrowserChatSender {
            mcp: Fake::new(vec![""]),
            routes: BTreeMap::from([("session_a".to_owned(), route())]),
            tab_file: None,
        };
        assert!(sender.serves("session_a"));
        assert!(!sender.serves("session_b"));
        let error = sender.send_message("session_b", "m", "k").unwrap_err();
        assert_eq!(error.code, "cloud_sender_unreachable");
        assert!(error.message.contains("browser_chat_no_route"));
    }

    #[test]
    fn discovery_failure_is_retryable_before_send() {
        let mut fake = Fake::new(vec![""]);
        fake.fail = Some("browser_tabs");
        let sender = BrowserChatSender {
            mcp: fake,
            routes: BTreeMap::from([(
                "telegram".to_owned(),
                ChatRoute {
                    project: true,
                    ..route()
                },
            )]),
            tab_file: None,
        };
        let error = sender.send_message("session_tg", "m", "k").unwrap_err();
        assert_eq!(error.code, "cloud_sender_unreachable");
        assert!(error.message.contains("before send"));
    }

    #[test]
    fn stdio_script_handshakes_then_calls_once() {
        let script = stdio_script("browser_status", &json!({}));
        let lines: Vec<Value> = script
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines[0]["method"], "initialize");
        assert_eq!(lines[1]["method"], "notifications/initialized");
        assert_eq!(lines[2]["params"]["name"], "browser_status");
        assert!(stdio_response(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#).is_none());
        assert!(stdio_response(r#"{"jsonrpc":"2.0","id":2,"result":{}}"#).is_some());
    }

#[cfg(not(unix))]
#[test]
fn explicit_remote_browser_delivery_does_not_require_local_cache() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("tabs.json");
    // A forged cached record is never adopted as an owner-bound route.
    let sidecar = route_memory_path(&path);
    let supplied = r#"{"foreign":{"route":"project","browser_id":"browser","url_prefix":"https://claude.ai/code/project/chan_1"}}"#;
    std::fs::write(&sidecar, supplied).unwrap();
    assert!(remembered_route(&path,"foreign").is_none());
    assert!(remember_route(&path,"session_a","project",&route()).is_err());
    let sender = BrowserChatSender {
        mcp: Fake::fresh(vec![""]),
        routes: BTreeMap::from([("session_a".to_owned(),route())]),
        tab_file: Some(path.clone()),
    };
    sender.send_message("session_a","m","k").unwrap();
    assert!(!path.exists());
    assert_eq!(std::fs::read_to_string(sidecar).unwrap(),supplied);
}
