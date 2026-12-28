    use super::*;
    use std::cell::RefCell;
    use std::sync::{Arc, Barrier, Mutex};

    fn route() -> ChatRoute {
        ChatRoute {
            project: false,
            browser_id: "browser".into(),
            url_prefix: "https://claude.ai/code/project/chan_1".into(),
            composer: ComposerTarget::Project,
            composer_label: Some("Write your prompt to Claude".into()),
        }
    }

    #[cfg(unix)]
    #[test]
    fn explicit_delivery_uses_cli_and_preserves_not_found() {
        use std::os::unix::fs::PermissionsExt;
        let script =
            std::env::temp_dir().join(format!("herder-explicit-cloud-{}", std::process::id()));
        std::fs::write(
            &script,
            "#!/bin/sh\nif [ \"$3\" = \"session_missing\" ]; then printf '%s' '{\"ok\":false,\"session_id\":\"session_missing\",\"error\":\"Request not allowed\"}'; exit 1; fi\nprintf '%s' '{\"ok\":true,\"session_id\":\"session_target\"}'\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let sender = CloudCallbackSender::<AnyBrowserMcp> {
            browser: None,
            cli: ClaudeCliCloudSessionSender {
                executable: script.to_string_lossy().into_owned(),
                config_dir: std::env::temp_dir(),
            },
        };
        assert_eq!(
            sender
                .send_explicit("session_target", "hello", "key")
                .unwrap()["ok"],
            true
        );
        assert_eq!(
            sender
                .send_explicit("session_missing", "hello", "key")
                .unwrap_err()
                .code,
            "cloud_session_not_found"
        );
        std::fs::remove_file(script).unwrap();
    }

    #[cfg(unix)]
    fn callback_cli(found: bool, name: &str) -> ClaudeCliCloudSessionSender {
        use std::os::unix::fs::PermissionsExt;
        let script = std::env::temp_dir().join(format!(
            "herder-callback-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let response = if found {
            r#"printf '%s' '{"ok":true,"session_id":"session_target"}'"#
        } else {
            r#"printf '%s' '{"ok":false,"session_id":"session_target","error":"Request not allowed"}'; exit 1"#
        };
        std::fs::write(&script, format!("#!/bin/sh\n{response}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        ClaudeCliCloudSessionSender {
            executable: script.to_string_lossy().into_owned(),
            config_dir: std::env::temp_dir(),
        }
    }

    #[cfg(unix)]
    #[test]
    fn callback_cli_success_never_touches_the_browser() {
        let sender = CloudCallbackSender {
            browser: Some(BrowserChatSender {
                mcp: Fake::fresh(vec![""]),
                routes: BTreeMap::from([("session_target".to_owned(), route())]),
                tab_file: None,
            }),
            cli: callback_cli(true, "success"),
        };
        assert_eq!(
            sender
                .send_message("session_target", "hello", "key")
                .unwrap()["ok"],
            true
        );
        assert!(sender.browser.as_ref().unwrap().mcp.tools().is_empty());
        std::fs::remove_file(&sender.cli.executable).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn callback_not_found_uses_an_exact_browser_route() {
        let sender = CloudCallbackSender {
            browser: Some(BrowserChatSender {
                mcp: Fake::fresh(vec![""]),
                routes: BTreeMap::from([("session_target".to_owned(), route())]),
                tab_file: None,
            }),
            cli: callback_cli(false, "exact-fallback"),
        };
        sender
            .send_message("session_target", "hello", "key")
            .unwrap();
        assert!(!sender.browser.as_ref().unwrap().mcp.tools().is_empty());
        std::fs::remove_file(&sender.cli.executable).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn callback_not_found_uses_an_explicitly_bootstrapped_project_binding() {
        let dir = tempfile::tempdir().unwrap();
        let tabs = dir.path().join("tabs.json");
        let project = ChatRoute {
            project: true,
            ..route()
        };
        let mut sender = CloudCallbackSender {
            browser: Some(BrowserChatSender {
                mcp: Fake::fresh(vec![""]),
                routes: BTreeMap::from([("telegram".to_owned(), project)]),
                tab_file: Some(tabs.clone()),
            }),
            cli: callback_cli(false, "project-fallback"),
        };
        let browser = sender.browser.as_mut().unwrap();
        assert!(!browser.serves("session_target"));
        assert!(!route_memory_path(&tabs).exists());
        browser.mcp.owner_tab_url = "https://claude.ai/code/project/chan_1/chat/session_target";
        assert_eq!(
            browser.bootstrap_project_binding("session_target").unwrap(),
            "telegram"
        );
        assert_eq!(browser.mcp.tools(), ["browser_tabs"]);
        assert!(browser.serves("session_target"));
        // A stored binding works after the discovery tab is gone.
        browser.mcp.owner_tab_url = "https://claude.ai/code/project/chan_1";
        sender
            .send_message("session_target", "hello", "key")
            .unwrap();
        let browser = sender.browser.as_ref().unwrap();
        assert!(
            browser
                .mcp
                .tools()
                .iter()
                .any(|tool| tool == "browser_type")
        );
        std::fs::remove_file(&sender.cli.executable).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn callback_discovers_only_an_exact_project_session_and_requires_persistence() {
        let dir = tempfile::tempdir().unwrap();
        let tabs = dir.path().join("tabs.json");
        let sidecar = route_memory_path(&tabs);
        let project = ChatRoute {
            project: true,
            ..route()
        };
        let mut sender = CloudCallbackSender {
            browser: Some(BrowserChatSender {
                mcp: Fake {
                    owner_tab_url: "https://claude.ai/code/project/chan_1/chat/session_targetExtra",
                    ..Fake::fresh(vec![""])
                },
                routes: BTreeMap::from([("telegram".to_owned(), project)]),
                tab_file: Some(tabs.clone()),
            }),
            cli: callback_cli(false, "auto-bootstrap"),
        };
        let send = |sender: &CloudCallbackSender<Fake>| {
            sender.send_message("session_target", "hello", "key")
        };
        assert_eq!(send(&sender).unwrap_err().code, "cloud_session_not_found");
        assert!(!sidecar.exists());
        assert_eq!(
            sender.browser.as_ref().unwrap().mcp.tools(),
            ["browser_tabs"]
        );

        sender.browser.as_mut().unwrap().mcp.owner_tab_url =
            "https://claude.ai/code/project/chan_1/chat/session_target";
        // A directory at the sidecar path forces the atomic rename to fail.
        std::fs::create_dir(&sidecar).unwrap();
        let error = send(&sender).unwrap_err();
        assert_eq!(error.code, "cloud_sender_unreachable");
        assert!(
            error
                .message
                .contains("browser_chat_route_memory_write_failed")
        );
        assert_eq!(
            sender.browser.as_ref().unwrap().mcp.tools(),
            ["browser_tabs", "browser_tabs"]
        );

        std::fs::remove_dir(&sidecar).unwrap();
        send(&sender).unwrap();
        assert_eq!(
            remembered_route(&tabs, "session_target").unwrap().route,
            "telegram"
        );
        assert!(
            sender
                .browser
                .as_ref()
                .unwrap()
                .mcp
                .tools()
                .iter()
                .any(|tool| tool == "browser_type")
        );
        std::fs::remove_file(&sender.cli.executable).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn callback_not_found_with_only_wildcard_fails_without_browser_delivery() {
        let sender = CloudCallbackSender {
            browser: Some(BrowserChatSender {
                mcp: Fake::fresh(vec![""]),
                routes: BTreeMap::from([(WILDCARD.to_owned(), route())]),
                tab_file: None,
            }),
            cli: callback_cli(false, "wildcard"),
        };
        assert_eq!(
            sender
                .send_message("session_target", "hello", "key")
                .unwrap_err()
                .code,
            "cloud_session_not_found"
        );
        assert!(sender.browser.as_ref().unwrap().mcp.tools().is_empty());
        std::fs::remove_file(&sender.cli.executable).unwrap();
    }

    /// Scripted bezbrowser: answers by tool and records every call. Tab 4 is
    /// the owner's open chat and is never touched; tab 6 is Herder's own tab
    /// when `own_tab` is set; `create` opens tab 9. Each tab replays its
    /// composer texts and then repeats the last one.
    struct Fake {
        calls: RefCell<Vec<(String, Value)>>,
        composer: RefCell<BTreeMap<u64, Vec<&'static str>>>,
        own_tab: bool,
        owner_tab_url: &'static str,
        fail: Option<&'static str>,
    }

    impl Fake {
        fn new(own: Vec<&'static str>) -> Self {
            Self {
                calls: RefCell::default(),
                composer: RefCell::new(BTreeMap::from([
                    (4, vec!["owner draft"]),
                    (6, own.clone()),
                    (9, own),
                ])),
                own_tab: true,
                owner_tab_url: "https://claude.ai/code/project/chan_1?thread=t",
                fail: None,
            }
        }
        fn fresh(own: Vec<&'static str>) -> Self {
            Self {
                own_tab: false,
                ..Self::new(own)
            }
        }
        fn tools(&self) -> Vec<String> {
            self.calls
                .borrow()
                .iter()
                .map(|(tool, _)| tool.clone())
                .collect()
        }
        fn calls_on(&self, tab: u64, tool: &str) -> Vec<Value> {
            self.calls
                .borrow()
                .iter()
                .filter(|(name, args)| name == tool && args["tabId"] == tab)
                .map(|(_, args)| args.clone())
                .collect()
        }
        fn touched(&self, tab: u64) -> bool {
            self.calls
                .borrow()
                .iter()
                .any(|(_, args)| args["tabId"] == tab)
        }
    }

    impl BrowserMcp for Fake {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            self.calls.borrow_mut().push((tool.into(), args.clone()));
            if self.fail == Some(tool) {
                return Err(ParentSinkError::unknown("browser_chat_tool_error"));
            }
            Ok(match (tool, args["action"].as_str()) {
                ("browser_tabs", Some("list")) => {
                    let mut tabs = vec![json!({"tabId":4,"active":true,
                        "url":self.owner_tab_url})];
                    if self.own_tab {
                        tabs.push(json!({"tabId":6,"url":"https://claude.ai/code/project/chan_1/chat/session_target"}));
                    }
                    json!({"tabs": tabs})
                }
                ("browser_tabs", Some("create")) => {
                    json!({"browserId":"browser","tab":{"tabId":9,"url":"x"},
                           "lease":{"tabId":9,"leaseId":"fresh","fence":1},"sessionId":"s"})
                }
                ("browser_tab_claim", _) => json!({"leaseId":"lease"}),
                ("browser_evaluate", _)
                    if args["expression"].as_str().unwrap().contains("innerText") =>
                {
                    let tab = args["tabId"].as_u64().unwrap();
                    let mut composer = self.composer.borrow_mut();
                    let states = composer.get_mut(&tab).unwrap();
                    let text = if states.len() > 1 {
                        states.remove(0)
                    } else {
                        states[0]
                    };
                    json!({"result":{"value":{"found": text != "<missing>","text":text}}})
                }
                _ => json!({"ok":true}),
            })
        }
    }

    struct ConcurrentFake {
        list_barrier: Barrier,
        next_tab: Mutex<u64>,
    }

    impl ConcurrentFake {
        fn new() -> Self {
            Self {
                list_barrier: Barrier::new(2),
                next_tab: Mutex::new(9),
            }
        }
    }

    impl BrowserMcp for ConcurrentFake {
        fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
            match (tool, args["action"].as_str()) {
                ("browser_tabs", Some("list")) => {
                    self.list_barrier.wait();
                    Ok(json!({"tabs": []}))
                }
                ("browser_tabs", Some("create")) => {
                    let mut next_tab = self.next_tab.lock().unwrap();
                    let tab_id = *next_tab;
                    *next_tab += 1;
                    Ok(json!({
                        "tab":{"tabId":tab_id,"url":args["url"]},
                        "lease":{"tabId":tab_id,"leaseId":format!("lease-{tab_id}")}
                    }))
                }
                ("browser_evaluate", _) => Ok(json!({
                    "result":{"value":{"found":true,"text":""}}
                })),
                _ => Ok(json!({"ok":true})),
            }
        }
    }

    fn typed(calls: &[Value]) -> Vec<String> {
        calls
            .iter()
            .map(|args| args["text"].as_str().unwrap().to_owned())
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn stdio_client_reads_the_call_answer_and_passes_the_client_id() {
        use std::os::unix::fs::PermissionsExt;
        let script = std::env::temp_dir().join(format!("herder-bb-stdio-{}", std::process::id()));
        std::fs::write(
            &script,
            "#!/bin/sh\n[ \"$2\" = herder-test ] || exit 3\nread a; read b; read c\nprintf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}' '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"structuredContent\":{\"typed\":true}}}'\nexec sleep 10\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
        let client = StdioBrowserMcp {
            command: vec![script.to_string_lossy().into_owned()],
            client_id: "herder-test".into(),
        };
        let started = std::time::Instant::now();
        assert_eq!(
            client.call("browser_type", json!({})).unwrap()["typed"],
            true
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        std::fs::remove_file(script).unwrap();
    }

#[path = "tests/route_tab_tests.rs"]
mod route_tab_tests;
#[path = "tests/delivery_tests.rs"]
mod delivery_tests;
#[path = "tests/transport_tests.rs"]
mod transport_tests;
