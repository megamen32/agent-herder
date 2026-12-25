use super::*;

#[test]
fn account_limit_warns_when_inventory_is_incomplete() {
    for (count, kept, partial) in [(0, 0, false), (64, 64, false), (65, 64, true)] {
        let (ids, warning) = limit_accounts((0..count).map(|i| i.to_string()).collect());
        assert_eq!((ids.len(), warning), (kept, partial));
    }
}

#[test]
fn direct_result_adds_balance_without_losing_account_identity() {
    for (direct, expected) in [
        (
            json!({"state":"reported","balance_usd":12.0,"limit_reached":false}),
            Some(12.0),
        ),
        (json!({"state":"unknown","balance_usd":null}), None),
    ] {
        let row = merge_direct(parse_usage("a", &Value::Null), &direct);
        assert_eq!(row["balance_usd"].as_f64(), expected);
        assert_eq!(row["limit_reached"], direct["limit_reached"]);
        assert!(row["backend_id"].as_str().unwrap().starts_with("omni-"));
    }
    let stale = parse_usage(
        "a",
        &json!({"quotas":{"credits":{"remaining":2,"currency":"USD"}}}),
    );
    let denied = merge_direct(stale, &json!({"state":"unknown","error_class":"auth"}));
    assert_eq!(denied["error_class"], "auth");
    assert!(denied["available_usd"].is_null());
}

#[test]
fn provider_keys_reject_masked_or_other_providers() {
    let body = json!({"connections":[
        {"id":"a","provider":"openrouter","apiKey":"sk-or-v1-fixture"},
        {"id":"b","provider":"openrouter","apiKey":"sk-or-v1-****end"},
        {"id":"c","provider":"other","apiKey":"sk-or-v1-fixture"}
    ]});
    let got = provider_keys(&body);
    assert_eq!(got.len(), 1);
    assert!(got.contains_key("a"));
    assert!(provider_keys(&Value::Null).is_empty());
}

#[test]
fn parses_local_router_settings_without_exposing_values() {
    for (input, port, key) in [
        (
            "PORT=20130\nOMNIROUTE_API_KEY=abc\n",
            Some(20130),
            Some("abc"),
        ),
        ("PORT=0\nOMNIROUTE_API_KEY=\n", None, None),
        ("# PORT=1\n", None, None),
    ] {
        let result = settings(input);
        assert_eq!(result.as_ref().map(|s| s.0), port);
        assert_eq!(result.as_ref().map(|s| s.1.as_str()), key);
    }
}

#[test]
fn router_money_is_not_mislabeled_as_account_balance() {
    for (input, state, amount) in [
        (
            json!({"quotas":{"credits":{"remaining":12.5,"currency":"USD"}}}),
            "reported",
            Some(12.5),
        ),
        (
            json!({"quotas":{"credits":{"remaining":4,"currency":"EUR"}}}),
            "unknown",
            None,
        ),
        (
            json!({"quotas":{"credits":{"remaining":0,"currency":"USD","unlimited":true}}}),
            "unknown",
            None,
        ),
        (json!({"message":"unavailable"}), "unknown", None),
    ] {
        let result = parse_usage("id", &input);
        assert_eq!(result["state"], state);
        assert_eq!(result["available_usd"].as_f64(), amount);
        assert!(result["balance_usd"].is_null());
    }
}

#[test]
fn merge_keeps_direct_balance_and_adds_account_readings() {
    for (direct, accounts, state, source) in [
        (
            json!({"state":"unknown"}),
            vec![json!({"state":"reported"})],
            "reported",
            Some("omniroute_usage_api"),
        ),
        (
            json!({"state":"reported","source":"direct"}),
            vec![json!({"state":"reported"})],
            "reported",
            Some("direct"),
        ),
        (
            json!({"state":"unknown"}),
            vec![json!({"state":"unknown"})],
            "unknown",
            None,
        ),
    ] {
        let result = merge(
            direct,
            Some(AccountRead {
                accounts,
                partial: true,
            }),
        );
        assert_eq!(result["state"], state);
        assert_eq!(result["source"].as_str(), source);
        assert_eq!(result["accounts_partial"], true);
    }
    let direct = json!({"state":"unknown","accounts":[{"backend_id":"omni-a","windows":[{"window":"daily"}]}]});
    let report = AccountRead {
        accounts: vec![json!({"backend_id":"omni-a","state":"reported","balance_usd":1.0})],
        partial: false,
    };
    let result = merge(direct, Some(report));
    assert_eq!(result["accounts"][0]["windows"][0]["window"], "daily");
}

#[test]
fn pool_avoids_auth_failures_and_excludes_credit_percentages() {
    let direct = json!({"state":"unknown", "windows":[{"window":"credits"},{"window":"daily"}], "accounts":[
        {"backend_id":"a","windows":[{"window":"daily","remaining_percent":90}]},
        {"backend_id":"b","windows":[{"window":"daily","remaining_percent":40}]},
        {"backend_id":"c","windows":[{"window":"daily","remaining_percent":90,"limit_reached":true}]}
    ]});
    let reading = AccountRead {
        partial: false,
        accounts: vec![
            json!({"backend_id":"a","state":"unknown","error_class":"auth"}),
            json!({"backend_id":"b","state":"reported","limit_reached":true}),
            json!({"backend_id":"c","state":"reported"}),
        ],
    };
    let result = merge(direct, Some(reading));
    assert_eq!(result["windows"].as_array().unwrap().len(), 1);
    assert_eq!(result["windows"][0]["best_backend_id"], "b");
    assert_eq!(result["windows"][0]["remaining_sum_percent"], 40.0);
    assert_eq!(result["windows"][0]["partial"], true);
    assert_eq!(result["windows"][0]["exhausted_accounts"], 1);
    let fallback = merge(
        json!({"windows":[{"window":"credits"},{"window":"daily"}]}),
        None,
    );
    assert_eq!(fallback["windows"].as_array().unwrap().len(), 1);
    assert_eq!(fallback["windows"][0]["window"], "daily");
}

#[test]
fn window_selection_is_independent_of_usd_errors_but_obeys_all_windows() {
    for (other_window, expected) in [(30.0, "a"), (0.0, "b")] {
        let direct = json!({"windows":[{"window":"daily"}],"accounts":[
            {"backend_id":"a","windows":[{"window":"daily","remaining_percent":90},{"window":"weekly","remaining_percent":other_window}]},
            {"backend_id":"b","windows":[{"window":"daily","remaining_percent":40}]}
        ]});
        let reading = AccountRead {
            partial: false,
            accounts: vec![
                json!({"backend_id":"a","state":"unknown","error_class":"timeout"}),
                json!({"backend_id":"b","state":"reported"}),
            ],
        };
        let result = merge(direct, Some(reading));
        assert_eq!(result["windows"][0]["remaining_sum_percent"], 130.0);
        assert_eq!(result["windows"][0]["best_backend_id"], expected);
    }
}

#[test]
fn known_auth_failure_is_not_hidden_by_an_unavailable_balance() {
    for (previous, current, expected) in [
        ("auth", "unknown", "auth"),
        ("insufficient_balance", "unknown", "insufficient_balance"),
        ("auth", "reported", "balance_unavailable"),
        ("provider_error", "unknown", "balance_unavailable"),
    ] {
        let direct = json!({"accounts":[{"backend_id":"a","error_class":previous,"windows":[]}]});
        let reading = AccountRead {
            partial: false,
            accounts: vec![
                json!({"backend_id":"a","state":current,"error_class":"balance_unavailable"}),
            ],
        };
        assert_eq!(
            merge(direct, Some(reading))["accounts"][0]["error_class"],
            expected
        );
    }
}

#[test]
fn insufficient_balance_survives_live_auth_and_stays_out_of_window_summary() {
    for previous_class in ["credits_exhausted", "insufficient_balance"] {
        let direct = json!({"state":"reported","windows":[{"window":"daily"}],"accounts":[
            {"backend_id":"a","state":"unknown","error_class":previous_class,
                "windows":[{"window":"daily","remaining_percent":99,"reset_at":100}]},
            {"backend_id":"b","state":"reported",
                "windows":[{"window":"daily","remaining_percent":40,"reset_at":200}]}
        ]});
        let reading = AccountRead {
            partial: false,
            accounts: vec![
                json!({"backend_id":"a","state":"unknown","error_class":"auth"}),
                json!({"backend_id":"b","state":"reported"}),
            ],
        };
        let result = merge(direct, Some(reading));
        assert_eq!(result["accounts"][0]["error_class"], "insufficient_balance");
        assert_eq!(result["accounts"][0]["balance_error_class"], "auth");
        assert_eq!(result["accounts"][0]["windows"][0]["remaining_percent"], 99);
        assert_eq!(result["windows"][0]["remaining_sum_percent"], 40.0);
        assert_eq!(result["windows"][0]["used_percent"], 60.0);
        assert_eq!(result["windows"][0]["reset_at"], 200);
        assert_eq!(result["windows"][0]["accounts"], 1);
        assert_eq!(result["windows"][0]["best_backend_id"], "b");
    }
}

#[test]
fn insufficient_balance_is_not_cleared_by_key_only_result_but_live_balance_can_recover() {
    let direct = json!({"state":"reported","windows":[{"window":"daily"}],"accounts":[
        {"backend_id":"a","state":"unknown","error_class":"insufficient_balance",
            "windows":[{"window":"daily","remaining_percent":99}]},
        {"backend_id":"b","state":"reported","windows":[{"window":"daily","remaining_percent":40}]}
    ]});
    for (live, expected_class, expected_sum, expected_pick) in [
        (
            json!({"backend_id":"a","state":"reported","error_class":"balance_unavailable",
            "balance_usd":null,"limit_remaining_usd":5}),
            json!("insufficient_balance"),
            40.0,
            "b",
        ),
        (
            json!({"backend_id":"a","state":"reported","error_class":null,
            "balance_usd":12.0,"limit_reached":false}),
            Value::Null,
            139.0,
            "a",
        ),
    ] {
        let result = merge(
            direct.clone(),
            Some(AccountRead {
                partial: false,
                accounts: vec![live, json!({"backend_id":"b","state":"reported"})],
            }),
        );
        assert_eq!(result["accounts"][0]["error_class"], expected_class);
        assert_eq!(result["accounts"][0]["windows"][0]["remaining_percent"], 99);
        assert_eq!(result["windows"][0]["remaining_sum_percent"], expected_sum);
        assert_eq!(result["windows"][0]["best_backend_id"], expected_pick);
    }
}

#[test]
fn recovered_balance_restores_windows_missing_from_the_router_pool() {
    use crate::application::plan_accounts::{Account, Snapshot, summarize};
    use crate::application::router_quota::backend_id;

    let now = chrono::DateTime::parse_from_rfc3339("2026-12-25T00:00:00Z")
        .unwrap()
        .timestamp_millis();
    let recovered_id = backend_id("omni", "recovered");
    let other_id = backend_id("omni", "other");
    let recovered_snapshot = Snapshot {
        connection_id: "recovered".to_owned(),
        window_key: "daily".to_owned(),
        remaining_percent: Some(90.0),
        exhausted: false,
        next_reset_at: Some("2026-12-25T12:00:00Z".to_owned()),
        created_at: "2026-12-25T00:00:00Z".to_owned(),
    };

    for another_account in [false, true] {
        let mut accounts = vec![Account {
            id: "recovered".to_owned(),
            status: Some("insufficient_balance".to_owned()),
        }];
        let mut snapshots = vec![recovered_snapshot.clone()];
        if another_account {
            accounts.push(Account {
                id: "other".to_owned(),
                status: None,
            });
            snapshots.push(Snapshot {
                connection_id: "other".to_owned(),
                window_key: "weekly".to_owned(),
                remaining_percent: Some(40.0),
                next_reset_at: None,
                ..recovered_snapshot.clone()
            });
        }
        let pool = summarize("openrouter", &accounts, &snapshots, now).unwrap();
        assert!(
            pool["windows"]
                .as_array()
                .unwrap()
                .iter()
                .all(|w| w["window"] != "daily")
        );
        assert_eq!(pool["accounts"][0]["windows"][0]["window"], "daily");

        // Same data flow as quota_providers::all: the direct reading retains
        // only the router's summarized windows and per-account facts.
        let mut direct = json!({"state":"reported"});
        direct["accounts"] = pool["accounts"].clone();
        direct["windows"] = pool["windows"].clone();

        // Exercise the actual provider parser and per-account merge; cent
        // rounding, key-only reads and missing cap evidence cannot prove a
        // key is exhausted. A confirmed cap with zero raw remaining can.
        for (balance, key, authoritative) in [
            (
                None,
                Some(json!({"data":{"limit":10,"limit_remaining":5}})),
                false,
            ),
            (Some(0.0), None, false),
            (Some(12.0), None, true),
            (
                Some(12.0),
                Some(json!({"data":{"limit":10,"limit_remaining":0}})),
                false,
            ),
            (
                Some(12.0),
                Some(json!({"data":{"limit":10,"limit_remaining":0.004}})),
                true,
            ),
            (
                Some(12.0),
                Some(json!({"data":{"limit":10,"limit_remaining":null}})),
                true,
            ),
            (
                Some(12.0),
                Some(json!({"data":{"limit":null,"limit_remaining":0}})),
                true,
            ),
        ] {
            let credits =
                balance.map(|left| json!({"data":{"total_credits":12.0,"total_usage":12.0-left}}));
            let provider =
                crate::adapters::openrouter_credits::parse(credits.as_ref(), key.as_ref());
            let mut live = vec![merge_direct(
                parse_usage("recovered", &Value::Null),
                &provider,
            )];
            if another_account {
                live.push(json!({"backend_id":other_id,"state":"reported"}));
            }
            let result = merge(
                direct.clone(),
                Some(AccountRead {
                    accounts: live,
                    partial: false,
                }),
            );
            let daily = result["windows"]
                .as_array()
                .unwrap()
                .iter()
                .find(|w| w["window"] == "daily");
            if authoritative {
                let daily = daily
                    .expect("positive authoritative balance restores the missing daily window");
                assert_eq!(daily["accounts"], 1);
                assert_eq!(daily["partial"], another_account);
                assert_eq!(daily["remaining_sum_percent"], 90.0);
                assert_eq!(daily["used_percent"], 10.0);
                assert_eq!(daily["reset_at"], now / 1000 + 12 * 3600);
                assert_eq!(daily["exhausted_accounts"], 0);
                assert_eq!(daily["best_backend_id"], recovered_id);
            } else {
                assert!(
                    daily.is_none(),
                    "key-only, exhausted balance, or confirmed exhausted key cap cannot recover the window"
                );
            }
            if another_account {
                let weekly = result["windows"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|w| w["window"] == "weekly")
                    .unwrap();
                assert_eq!(weekly["remaining_sum_percent"], 40.0);
                assert_eq!(weekly["best_backend_id"], other_id);
            }
        }
    }
}
