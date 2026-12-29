use super::*;

    #[test]
    fn callback_fallback_requires_an_allowed_cli_error_and_a_route() {
        let route = route();
        for (code, allowed) in [
            (None, false),
            (Some("cloud_session_not_found"), true),
            (Some("cloud_sender_unreachable"), true),
            (Some("cloud_send_timeout"), false),
            (Some("cloud_send_failed"), false),
            (Some("cloud_send_invalid_receipt"), false),
            (Some("cloud_send_unconfirmed"), false),
            (Some("invalid_cloud_session"), false),
        ] {
            let result = code.map_or(Ok(json!({"ok":true})), |code| {
                Err(ParentSinkError::unknown(code))
            });
            assert_eq!(cli_allows_browser_fallback(&result), allowed, "{code:?}");
            for observed in [None, Some(&route)] {
                assert_eq!(
                    callback_fallback(&result, observed),
                    observed.filter(|_| allowed)
                );
            }
        }
    }

    #[test]
    fn configured_route_requires_a_matching_project_binding_without_an_exact_route() {
        let project = ChatRoute {
            project: true,
            ..route()
        };
        let routes = BTreeMap::from([
            ("telegram".into(), project.clone()),
            ("session_exact".into(), route()),
            ("disabled".into(), route()),
            (WILDCARD.into(), project.clone()),
        ]);
        assert!(has_discoverable_project_route(&routes));
        assert!(!has_discoverable_project_route(&BTreeMap::from([(
            WILDCARD.into(),
            project.clone()
        )])));
        let binding = RouteBinding {
            route: "telegram".into(),
            browser_id: project.browser_id,
            url_prefix: project.url_prefix,
        };
        let wrong_browser = RouteBinding {
            browser_id: "other-browser".into(),
            ..binding.clone()
        };
        let wrong_url = RouteBinding {
            url_prefix: "https://claude.ai/other".into(),
            ..binding.clone()
        };
        let missing = RouteBinding {
            route: "missing".into(),
            ..binding.clone()
        };
        let disabled = RouteBinding {
            route: "disabled".into(),
            ..binding.clone()
        };
        let wildcard = RouteBinding {
            route: WILDCARD.into(),
            ..binding.clone()
        };
        for (session, observed, expected) in [
            ("session_exact", Some(&wrong_browser), Some("session_exact")),
            ("session_target", None, None),
            ("session_target", Some(&binding), Some("telegram")),
            ("session_target", Some(&wrong_browser), None),
            ("session_target", Some(&wrong_url), None),
            ("session_target", Some(&missing), None),
            ("session_target", Some(&disabled), None),
            ("session_target", Some(&wildcard), None),
            (WILDCARD, None, None),
        ] {
            assert_eq!(
                configured_route(&routes, session, observed).map(|(key, _)| key),
                expected,
                "{session}: {observed:?}"
            );
        }
    }

    #[test]
    fn wildcard_is_ignored_when_the_browser_transport_is_built() {
        let config = parse_config(
            r#"{"endpoint":"https://b/mcp","token_file":"/t","routes":{"*":{"browser_id":"b","url_prefix":"https://claude.ai/x"}}}"#,
        )
        .unwrap();
        assert!(transport(config).routes.is_empty());
    }

    #[test]
    fn config_requires_complete_https_routes() {
        let ok = r#"{"endpoint":"https://b/mcp","token_file":"/t","routes":{"*":
            {"browser_id":"b","url_prefix":"https://claude.ai/x","composer_label":"L"}}}"#;
        let config = parse_config(ok).unwrap();
        assert_eq!(config.client_id, "herder-callback");
        assert_eq!(config.routes["*"].composer, ComposerTarget::Project);
        assert!(parse_config(&ok.replace("https://claude", "http://claude")).is_err());
        assert!(parse_config(r#"{"endpoint":"e","token_file":"/t","routes":{}}"#).is_err());
        assert!(parse_config(&ok.replace("\"L\"", "\"L\",\"extra\":1")).is_err());
        let stdio = ok.replace(
            r#""endpoint":"https://b/mcp","token_file":"/t""#,
            r#""stdio_command":["node","cli.mjs"]"#,
        );
        assert!(matches!(
            transport(parse_config(&stdio).unwrap()).mcp,
            AnyBrowserMcp::Stdio(_)
        ));
        let both = ok.replace(
            r#""token_file":"/t""#,
            r#""token_file":"/t","stdio_command":["x"]"#,
        );
        assert!(parse_config(&both).is_err());
        assert!(parse_config(&ok.replace(r#","token_file":"/t""#, "")).is_err());
    }

    #[test]
    fn wildcard_is_not_a_session_route() {
        let other = ChatRoute {
            composer_label: Some("other".into()),
            ..route()
        };
        let routes = BTreeMap::from([
            ("*".to_owned(), route()),
            ("session_a".to_owned(), other.clone()),
        ]);
        assert_eq!(route_for(&routes, "session_a"), Some(&other));
        assert_eq!(route_for(&routes, "session_b"), None);
        assert_eq!(route_for(&BTreeMap::new(), "session_b"), None);
    }

    #[test]
    fn project_route_is_discovered_from_the_session_tab_without_wildcard_fallback() {
        let tg = ChatRoute {
            project: true,
            url_prefix: "https://claude.ai/code/project/tg".into(),
            ..route()
        };
        let routes = BTreeMap::from([
            ("*".to_owned(), route()),
            ("telegram".to_owned(), tg.clone()),
        ]);
        let tabs = BTreeMap::from([(
            "browser".to_owned(),
            json!({"tabs":[{"url":"https://claude.ai/code/project/tg/chat/session_telegram"}]}),
        )]);
        assert_eq!(
            project_route_for(&routes, "session_telegram", None, &tabs).unwrap(),
            Some(("telegram", &tg))
        );
        assert_eq!(
            project_route_for(&routes, "session_unknown", None, &tabs).unwrap(),
            None
        );
    }

    #[test]
    fn cached_project_route_works_without_open_discovery_tab() {
        let routes = BTreeMap::from([("telegram".to_owned(), route())]);
        assert_eq!(
            project_route_for(
                &routes,
                "session_telegram",
                Some("telegram"),
                &BTreeMap::new()
            )
            .unwrap(),
            Some(("telegram", &route()))
        );
    }

    #[test]
    fn ambiguous_project_tabs_fail_instead_of_using_the_wildcard() {
        let project = ChatRoute {
            project: true,
            ..route()
        };
        let routes = BTreeMap::from([
            ("*".to_owned(), route()),
            ("one".to_owned(), project.clone()),
            ("two".to_owned(), project),
        ]);
        let tabs = BTreeMap::from([(
            "browser".to_owned(),
            json!({"tabs":[{"url":"https://claude.ai/code/project/chan_1/chat/session_x"}]}),
        )]);
        assert_eq!(
            project_route_for(&routes, "session_x", None, &tabs),
            Err("browser_chat_ambiguous_route")
        );
    }

    #[test]
    fn exact_session_routes_are_not_discovery_candidates() {
        let routes = BTreeMap::from([("session_exact".to_owned(), route())]);
        let tabs = BTreeMap::from([(
            "browser".to_owned(),
            json!({"tabs":[{"url":"https://claude.ai/code/project/chan_1/chat/session_other"}]}),
        )]);
        assert_eq!(
            project_route_for(&routes, "session_other", None, &tabs).unwrap(),
            None
        );
    }

    #[test]
    fn discovery_matches_a_complete_valid_session_url_component() {
        assert!(url_has_session(
            "https://claude.ai/code/project/p/chat/session_01AbC",
            "session_01AbC"
        ));
        assert!(!url_has_session(
            "https://claude.ai/code/project/p/chat/session_01AbC-more",
            "session_01AbC"
        ));
        assert!(!url_has_session(
            "https://claude.ai/code/project/p?note=session_01AbC-more",
            "session_01AbC"
        ));
        assert!(!url_has_session(
            "https://claude.ai/code/project/p/chat/not-a-session",
            "not-a-session"
        ));
    }

    #[test]
    fn wildcard_is_never_a_discovery_candidate_even_if_misconfigured() {
        let wildcard = ChatRoute {
            project: true,
            ..route()
        };
        let routes = BTreeMap::from([("*".to_owned(), wildcard.clone())]);
        let tabs = BTreeMap::from([(
            "browser".to_owned(),
            json!({"tabs":[{"url":"https://claude.ai/code/project/chan_1/chat/session_x"}]}),
        )]);
        assert_eq!(
            project_route_for(&routes, "session_x", None, &tabs).unwrap(),
            None
        );
    }

    #[test]
    fn selector_quotes_the_label() {
        let tricky = ChatRoute {
            composer_label: Some(r#"a"b\c"#.into()),
            ..route()
        };
        assert_eq!(
            composer_selector(&tricky),
            r#"[data-testid="code-prompt-input"][aria-label="a\"b\\c"]"#
        );
    }

    #[test]
    fn selector_uses_localized_labels_for_the_composer_target() {
        let project = ChatRoute {
            composer_label: None,
            ..route()
        };
        assert_eq!(
            composer_selector(&project),
            r#"[data-testid="code-prompt-input"][aria-label="Write your prompt to Claude"],[data-testid="code-prompt-input"][aria-label="Напишите запрос для Claude"]"#
        );

        let thread = ChatRoute {
            composer: ComposerTarget::Thread,
            ..project
        };
        assert_eq!(
            composer_selector(&thread),
            r#"[data-testid="code-prompt-input"][aria-label="Reply to Claude"],[data-testid="code-prompt-input"][aria-label="Напишите ответ Claude"]"#
        );
    }

    #[test]
    fn config_parses_thread_composer_without_a_label() {
        let raw = r#"{"endpoint":"https://b/mcp","token_file":"/t","routes":{"*":
            {"browser_id":"b","url_prefix":"https://claude.ai/x","composer":"thread"}}}"#;
        let config = parse_config(raw).unwrap();
        assert_eq!(config.routes["*"].composer, ComposerTarget::Thread);
        assert_eq!(config.routes["*"].composer_label, None);
        assert!(parse_config(&raw.replace("thread", "sidebar")).is_err());
    }

    #[test]
    fn only_the_remembered_tab_is_herders_own() {
        let tabs = json!({"tabs":[
            {"tabId":9,"url":"https://github.com/"},
            {"tabId":8,"url":"https://claude.ai/code/project/chan_1","active":true},
            {"id":5,"url":"https://claude.ai/code/project/chan_1?thread=x"}]});
        assert_eq!(
            dedicated_tab(&tabs, &route(), Some(5)),
            TabDecision::UseTab(5)
        );
        assert_eq!(
            dedicated_tab(&tabs, &route(), None),
            TabDecision::CreateTab,
            "the owner's tab 8 is never picked"
        );
        assert_eq!(
            dedicated_tab(&tabs, &route(), Some(9)),
            TabDecision::CreateTab,
            "navigated away"
        );
        assert_eq!(
            dedicated_tab(&tabs, &route(), Some(3)),
            TabDecision::CreateTab,
            "closed"
        );
        let owner = tab_owner(&route());
        let owned = json!({"tabs":[
            {"tabId":8,"url":route().url_prefix,"leased":true,"owner":"other"},
            {"tabId":5,"url":route().url_prefix,"leased":true,"owner":owner},
            {"tabId":3,"url":route().url_prefix,"leased":true,"owner":owner}
        ]});
        assert_eq!(
            dedicated_tab(&owned, &route(), Some(8)),
            TabDecision::Ambiguous(vec![3, 5])
        );
        assert_eq!(
            dedicated_tab(
                &json!({"tabs":[owned["tabs"][1].clone()]}),
                &route(),
                Some(99)
            ),
            TabDecision::ReclaimTab(5)
        );
        assert_eq!(
            dedicated_tab(
                &json!({"tabs":[owned["tabs"][0].clone()]}),
                &route(),
                Some(8)
            ),
            TabDecision::CreateTab
        );
    }

    #[test]
    fn tab_memory_parses_and_tolerates_garbage() {
        assert_eq!(parse_tab_memory(r#"{"b u":7}"#).unwrap()["b u"].tab_id, 7);
        assert!(parse_tab_memory("not json").is_err());
        assert_eq!(
            tab_key(&route()),
            "browser https://claude.ai/code/project/chan_1"
        );
    }

    #[test]
    fn ambiguous_tab_choice_is_deterministic() {
        for (candidates, expected) in [(vec![], None), (vec![7], Some(7)), (vec![7, 3, 5], Some(3))]
        {
            assert_eq!(pick_ambiguous(&candidates), expected);
        }
    }

    #[test]
    fn tab_memory_route_compatibility() {
        let route = route();
        let owner = tab_owner(&route);
        for (browser_id, entry_owner, expected) in [
            ("", "", true),
            ("browser", "", true),
            (
                "",
                "herder:browser-chat:browser https://claude.ai/code/project/chan_1",
                true,
            ),
            ("other", &owner, false),
            ("browser", "other", false),
        ] {
            let entry = TabMemory {
                tab_id: 1,
                browser_id: browser_id.to_owned(),
                owner: entry_owner.to_owned(),
            };
            assert_eq!(memory_matches_route(&entry, &route), expected);
        }
    }

    #[test]
    fn renewal_uses_only_our_matching_lease() {
        let tabs = json!({"leases":[{"tabId": 3, "owner": "other", "leaseId": "wrong"},
            {"tabId": 3, "owner": "ours", "leaseId": "right"}]});
        assert_eq!(existing_lease_id(&tabs, 3, "ours"), Some("right"));
        assert_eq!(existing_lease_id(&tabs, 4, "ours"), None);
    }

    #[cfg(unix)]
    #[test]
    fn project_bindings_use_a_rollback_safe_sidecar() {
        let dir = std::env::temp_dir().join(format!("herder-route-cache-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let tabs = dir.join("tabs.json");
        std::fs::write(&tabs, r#"{"project":7}"#).unwrap();
        remember_route(&tabs, "session_tg", "telegram", &route()).unwrap();
        assert_eq!(
            remembered_route(&tabs, "session_tg").map(|binding| binding.route),
            Some("telegram".into())
        );
        assert_eq!(
            read_tab_memory(&tabs),
            parse_tab_memory(r#"{"project":7}"#).unwrap()
        );
        assert_eq!(route_memory_path(&tabs), dir.join("tabs.json.routes.json"));
        let _ = std::fs::remove_dir_all(dir);
    }
