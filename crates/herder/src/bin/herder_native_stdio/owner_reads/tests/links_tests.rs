use super::*;

    #[test]
    fn session_links_preserve_harness_and_host_constraints() {
        let mut f = Fixture::new();
        f.policy.harness = "codex".into();
        f.own();
        let resolve = |value: &str| {
            authorize_reference(&identity("alice"), &f.policy, &f.policy.instance, value)
        };
        assert!(resolve("codex://threads/native-owned?hostId=node").is_ok());
        assert!(resolve("codex://threads/native-owned?hostId=other").is_err());
        assert!(
            resolve("https://agent.bezrabotnyi.com/#/session/opencode%3Anative-owned").is_err()
        );
        assert!(resolve("https://not-herder.example/#/session/codex%3Anative-owned").is_err());
        assert!(
            authorize_reference(
                &identity("bob"),
                &f.policy,
                &f.policy.instance,
                "codex:native-owned"
            )
            .is_err()
        );
    }
    #[test]
    fn a_browser_chat_draft_id_resolves_as_it_was_bound() {
        let mut f = Fixture::new();
        f.policy.harness = "chatgpt".into();
        for (reference, native, alias) in [
            ("asking-draft", "chatgpt::draft%3A77f9b410-2a81-42a9-a71f-9499640d58ee", "draft:77f9b410-2a81-42a9-a71f-9499640d58ee"),
            ("asking-lasting", "chatgpt::c/6951aa70-0000-8000-8000-000000000001", "c/6951aa70-0000-8000-8000-000000000001"),
        ] {
            f.create("alice", reference, &f.policy.instance, native);
            // The display alias can also be the literal ID of a different bound session.
            f.create("alice", &format!("{reference}-alias"), &f.policy.instance, alias);
            let (found, address, by_native) =
                authorize_reference(&identity("alice"), &f.policy, &f.policy.instance, native)
                    .expect(native);
            assert_eq!(found.0, reference);
            assert_eq!(address.native_session_id, native);
            assert!(by_native);
            assert!(
                authorize_reference(&identity("bob"), &f.policy, &f.policy.instance, native).is_err()
            );
        }
    }
    #[test]
    fn opaque_native_ids_are_not_percent_decoded() {
        let f = Fixture::new();
        f.create("alice", "percent-owned", &f.policy.instance, "native%id");
        assert!(
            authorize_reference(
                &identity("alice"),
                &f.policy,
                &f.policy.instance,
                "native%id"
            )
            .is_ok()
        );
    }
    #[test]
    fn messages_resolve_an_exact_registered_native_session_id_without_adoption() {
        let mut f = Fixture::new();
        f.policy.harness = "external-ahap".into();
        // External harnesses must prove their exact owner through a bound creation
        // receipt. Legacy registrations alone are not authority for a new profile.
        f.create_with_harness(
            "alice", "owned-ses", &f.policy.instance, "tenant::thread",
            Some(&f.policy.harness),
        );
        assert!(
            authorize_reference(&identity("bob"), &f.policy, &f.policy.instance, "tenant::thread")
                .is_err()
        );
        let request = catalog::Request::Session(catalog::Session::Messages {
            session_ref: "tenant::thread".into(),
            cursor: None,
            last: None,
        });
        let result = payload(f.invoke(request, |method, params| {
            assert_eq!(method, "getSessionMessages");
            assert_eq!(
                params,
                json!({"id": "tenant::thread", "limit": 200})
            );
            Ok(json!([{"id":"message-1","role":"user","text":"native read"}]))
        }));
        assert_eq!(result["session_ref"], "owned-ses");
        assert_eq!(
            result["requested_reference"],
            "tenant::thread"
        );
        assert_eq!(result["reference_kind"], "native_session_id");
        assert_eq!(
            result["native_session_id"],
            "tenant::thread"
        );
        assert_eq!(result["page"]["messages"][0]["text"], "native read");
    }
    #[test]
    fn external_native_reads_never_adopt_unbound_or_mismatched_receipts() {
        let mut f = Fixture::new();
        f.policy.harness = "external-ahap".into();
        f.create("alice", "legacy-ses", &f.policy.instance, "tenant::legacy");
        f.create_with_harness(
            "alice", "other-ses", &f.policy.instance, "tenant::other",
            Some("another-ahap"),
        );
        f.create_with_harness(
            "bob", "foreign-ses", &f.policy.instance, "tenant::foreign",
            Some(&f.policy.harness),
        );
        for native in ["tenant::unknown", "tenant::legacy", "tenant::other", "tenant::foreign"] {
            let result = payload(f.invoke(
                catalog::Request::Session(catalog::Session::Messages {
                    session_ref: native.into(),
                    cursor: None,
                    last: None,
                }),
                never,
            ));
            assert_eq!(result["code"], "unauthorized", "{native}");
        }
    }
    #[test]
    fn incomplete_or_malformed_export_is_not_silently_repaired() {
        for s in ["", "AA==", "AAA=", "/wAB", "YWJj"] {
            assert!(valid_base64(s), "{s}");
        }
        for s in ["A", "A===", "AB==", "AAB=", "AA=A", "====", "éé", "AA\n="] {
            assert!(!valid_base64(s), "{s}");
        }
        let mut bad = raw();
        bad.as_object_mut().unwrap().remove("complete");
        assert_eq!(validate_raw(&bad).unwrap_err(), "invalid_source_response");
        assert_eq!(
            validate_raw(&Value::Null).unwrap_err(),
            "source_unavailable"
        );
    }
    #[test]
    fn empty_registry_and_unsupported_cursor_never_fetch_native() {
        let f = Fixture::new();
        assert_eq!(payload(f.invoke(sessions(), never))["sessions"], json!([]));
        assert_eq!(
            payload(f.invoke(
                catalog::Request::Discover(catalog::Discover::Projects { instance_ref: None }),
                never
            ))["projects"],
            json!([])
        );
        f.own();
        let request = catalog::Request::Session(catalog::Session::Recent {
            session_ref: "owned".into(),
            cursor: Some("foreign-cursor".into()),
        });
        assert_eq!(
            payload(f.invoke(request, never))["code"],
            "unsupported_cursor"
        );
    }
