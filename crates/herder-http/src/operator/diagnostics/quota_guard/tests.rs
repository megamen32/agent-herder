    use super::*;

    fn policy(enabled: bool, min: f64, allow: bool) -> Policy {
        Policy {
            enabled,
            min_remaining_percent: min,
            allow_unknown: allow,
        }
    }

    #[test]
    fn validate_policy_accepts_only_the_three_fields_in_range() {
        let cases = [
            (
                json!({"enabled":true,"minRemainingPercent":20,"onUnknown":"block"}),
                true,
            ),
            (
                json!({"enabled":false,"minRemainingPercent":0,"onUnknown":"allow"}),
                true,
            ),
            (
                json!({"enabled":true,"minRemainingPercent":100,"onUnknown":"block"}),
                true,
            ),
            (
                json!({"enabled":true,"minRemainingPercent":101,"onUnknown":"block"}),
                false,
            ),
            (
                json!({"enabled":true,"minRemainingPercent":-1,"onUnknown":"block"}),
                false,
            ),
            (
                json!({"enabled":"yes","minRemainingPercent":20,"onUnknown":"block"}),
                false,
            ),
            (
                json!({"enabled":true,"minRemainingPercent":20,"onUnknown":"ask"}),
                false,
            ),
            (json!({"enabled":true,"minRemainingPercent":20}), false),
            (
                json!({"enabled":true,"minRemainingPercent":20,"onUnknown":"block","x":1}),
                false,
            ),
            (json!("policy"), false),
        ];
        for (input, ok) in cases {
            assert_eq!(validate_policy(&input).is_ok(), ok, "{input}");
        }
        let parsed =
            validate_policy(&json!({"enabled":false,"minRemainingPercent":5,"onUnknown":"allow"}))
                .unwrap();
        assert_eq!(parsed, policy(false, 5.0, true));
    }

    #[test]
    fn parse_file_needs_version_one_and_a_valid_policy() {
        let good = json!({"version":1,"policy":{"enabled":true,"minRemainingPercent":20,"onUnknown":"block"}});
        assert_eq!(parse_file(&good), Some(default_policy()));
        let other_version = json!({"version":2,"policy":{"enabled":true,"minRemainingPercent":20,"onUnknown":"block"}});
        assert_eq!(parse_file(&other_version), None);
        assert_eq!(parse_file(&json!({"version":1})), None);
    }

    #[test]
    fn parse_put_rejects_unknown_fields_and_defaults_revision_to_empty() {
        let policy_json = json!({"enabled":true,"minRemainingPercent":30,"onUnknown":"allow"});
        assert_eq!(
            parse_put(&json!({"policy":policy_json,"revision":"abc"})),
            Ok((policy(true, 30.0, true), "abc".to_owned()))
        );
        assert_eq!(
            parse_put(&json!({"policy":policy_json})),
            Ok((policy(true, 30.0, true), String::new()))
        );
        assert_eq!(
            parse_put(&json!({"policy":policy_json,"extra":1})),
            Err("Unknown quota settings field")
        );
        assert_eq!(parse_put(&json!([])), Err("invalid JSON body"));
    }

    #[test]
    fn revision_is_stable_and_changes_with_the_policy() {
        let a = revision(&default_policy());
        assert_eq!(a, revision(&default_policy()));
        assert_eq!(a.len(), 64);
        assert_ne!(a, revision(&policy(true, 21.0, false)));
        assert_ne!(a, revision(&policy(true, 20.0, true)));
    }

    #[test]
    fn check_revision_needs_the_current_non_empty_token() {
        assert_eq!(check_revision("r1", "r1"), Ok(()));
        assert_eq!(check_revision("r1", "r2"), Err(CONFLICT));
        assert_eq!(check_revision("", ""), Err(CONFLICT));
        assert_eq!(check_revision("r1", ""), Err(CONFLICT));
    }

    #[test]
    fn write_refused_table() {
        let cases = [
            (
                Some("cross-site"),
                None,
                None,
                Some("cross-site settings write refused"),
            ),
            (Some("same-origin"), None, Some("h"), None),
            (None, Some("https://h"), Some("h"), None),
            (None, Some("http://h:8080"), Some("h:8080"), None),
            (
                None,
                Some("https://evil"),
                Some("h"),
                Some("origin mismatch"),
            ),
            (None, Some("https://h"), None, Some("origin mismatch")),
            (None, Some("null"), Some("h"), Some("invalid origin")),
            (None, None, None, None),
        ];
        for (site, origin, host, expected) in cases {
            assert_eq!(
                write_refused(site, origin, host),
                expected,
                "{site:?} {origin:?} {host:?}"
            );
        }
    }

    fn reading(state: &str, allowed: Value, windows: Value) -> Value {
        json!({"state": state, "allowed": allowed, "limit_reached": false, "windows": windows})
    }

    const NOW: i64 = 1_000_000;

    #[test]
    fn decide_table() {
        let fresh = |used: f64| json!([{"window":"primary_window","used_percent":used,"reset_at":2_000_000}]);
        let cases: Vec<(Policy, Value, &str, bool)> = vec![
            (
                policy(false, 20.0, false),
                Value::Null,
                "disabled_by_operator",
                true,
            ),
            (
                default_policy(),
                json!({"state":"unknown"}),
                "quota_unknown",
                false,
            ),
            (
                policy(true, 20.0, true),
                json!({"state":"unknown"}),
                "quota_unknown",
                true,
            ),
            (
                default_policy(),
                reading("reported", json!(false), fresh(10.0)),
                "provider_denied",
                false,
            ),
            (
                default_policy(),
                reading("reported", json!(true), fresh(90.0)),
                "below_reserve",
                false,
            ),
            (
                default_policy(),
                reading("reported", json!(true), fresh(70.0)),
                "reserve_available",
                true,
            ),
            (
                default_policy(),
                reading("reported", json!(true), fresh(81.0)),
                "below_reserve",
                false,
            ),
            (
                default_policy(),
                reading("reported", json!(true), fresh(80.0)),
                "reserve_available",
                true,
            ),
            (
                default_policy(),
                reading("reported", json!(true), json!([])),
                "quota_unknown",
                false,
            ),
            (
                default_policy(),
                reading(
                    "reported",
                    json!(true),
                    json!([{"window":"primary_window","used_percent":null}]),
                ),
                "quota_unknown",
                false,
            ),
            (
                policy(true, 20.0, true),
                reading(
                    "reported",
                    json!(true),
                    json!([{"window":"primary_window","used_percent":null}]),
                ),
                "quota_unknown",
                true,
            ),
            (
                default_policy(),
                reading(
                    "reported",
                    json!(true),
                    json!([{"window":"primary_window","used_percent":10,"reset_at":900}]),
                ),
                "quota_snapshot_expired",
                false,
            ),
        ];
        for (p, input, reason, allowed) in cases {
            let d = decide(&p, &input, NOW);
            assert_eq!((d.reason, d.allowed), (reason, allowed), "{input}");
            assert_eq!(d.checked_at_ms, NOW);
        }
    }

    #[test]
    fn decision_json_reports_lowest_window_and_null_without_windows() {
        let d = decide(
            &default_policy(),
            &reading(
                "reported",
                json!(true),
                json!([
                    {"window":"primary_window","used_percent":30,"reset_at":2_000_000},
                    {"window":"secondary_window","used_percent":45}
                ]),
            ),
            NOW,
        );
        let out = decision_json(&d);
        assert_eq!(out["allowed"], true);
        assert_eq!(out["remainingPercent"], 55.0);
        assert_eq!(out["windows"][0]["resetsAt"], 2_000_000);
        assert_eq!(out["windows"][1]["resetsAt"], Value::Null);
        let empty = decide(&default_policy(), &Value::Null, NOW);
        assert_eq!(decision_json(&empty)["remainingPercent"], Value::Null);
    }

    #[test]
    fn unavailable_view_blocks_with_empty_revision() {
        let out = unavailable_view(NOW);
        assert_eq!(out["revision"], "");
        assert_eq!(out["decision"]["allowed"], false);
        assert_eq!(out["decision"]["reason"], "quota_policy_unavailable");
        assert_eq!(out["policy"]["minRemainingPercent"], 20.0);
    }

    #[test]
    fn file_text_is_the_adapter_format() {
        let text = file_text(&policy(false, 15.0, true));
        let back: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(back["version"], 1);
        assert_eq!(parse_file(&back), Some(policy(false, 15.0, true)));
    }

    #[test]
    fn save_round_trip_and_stale_revision_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let first = load(dir.path()).unwrap();
        assert_eq!(first.policy, default_policy());
        let next = policy(false, 35.0, true);
        assert_eq!(
            save(dir.path(), &next, "stale"),
            Err(SaveError::Conflict(CONFLICT))
        );
        assert_eq!(save(dir.path(), &next, &first.revision), Ok(()));
        let stored = load(dir.path()).unwrap();
        assert_eq!(stored.policy, next);
        assert_eq!(stored.revision, revision(&next));
        assert!(!dir.path().join(format!("{FILE}.lock")).exists());
    }
