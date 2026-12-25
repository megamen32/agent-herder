use super::*;

#[test]
fn timestamp_accepts_only_rfc3339() {
    for (value, expected) in [
        (json!("1970-01-01T00:00:01Z"), Some(1000)),
        (json!("bad"), None),
        (Value::Null, None),
    ] {
        assert_eq!(timestamp(&value), expected);
    }
}

#[test]
fn management_error_names_a_missing_relay_credential() {
    for (body, expected) in [
        (
            json!({"error":"Hub relay credential unavailable"}),
            "hub_relay_credential_unavailable",
        ),
        (json!({"error":"other"}), "management_auth_unavailable"),
        (Value::Null, "management_auth_unavailable"),
    ] {
        assert_eq!(auth_error(&body), expected);
    }
}

#[test]
fn window_stock_prefers_reported_counts() {
    for (body, expected) in [
        (
            json!({"used":20,"limit":100,"unit":"requests","usedPercent":99}),
            Some(("requests", 80.0)),
        ),
        (
            json!({"used":5,"limit":12,"unit":"tokens"}),
            Some(("tokens", 7.0)),
        ),
        (json!({"usedPercent":15}), Some(("percent", 85.0))),
        (json!({"used":1,"limit":2,"unit":"usd"}), None),
        (json!({"usedPercent":101}), None),
    ] {
        assert_eq!(window_stock(&body), expected);
    }
}

#[test]
fn account_states_have_explicit_reasons() {
    for (state, expected) in [
        ("available", None),
        ("reauth", Some("auth")),
        ("paused", Some("account_paused")),
        ("exhausted", Some("quota_exhausted")),
        ("unknown", Some("account_unavailable")),
    ] {
        assert_eq!(account_failure(state), expected);
    }
}

#[test]
fn pool_windows_preserve_accounts_and_staleness() {
    let body = json!({"schema":"ocx.quota-pool/1","providers":[{"provider":"openai","accounts":[
        {"accountRef":"first","state":"available","windows":[{"id":"5h","usedPercent":20,"observedAt":"2026-12-16T00:00:00Z","resetsAt":"2026-12-16T05:00:00Z"}]},
        {"accountRef":"second","state":"available","windows":[{"id":"weekly","usedPercent":75,"observedAt":"2026-12-15T00:00:00Z","resetsAt":"2026-12-20T00:00:00Z"}]}
    ]}]});
    let now = DateTime::parse_from_rfc3339("2026-12-16T00:01:00Z")
        .unwrap()
        .timestamp_millis();
    let result = parse_pool(&body, now).unwrap();
    for (index, state, percent) in [(0, "reported", 20.0), (1, "stale", 75.0)] {
        assert_eq!(result["accounts"][index]["state"], state);
        assert_eq!(
            result["accounts"][index]["windows"][0]["used_percent"],
            percent
        );
    }
    assert_eq!(result["state"], "reported");
    assert_eq!(result["accounts"][1]["age_seconds"], 86460);
    assert_eq!(result["used_percent"], 20.0);
    assert!(
        result["accounts"][0]["windows"][0]["remaining_percent_per_hour"]
            .as_f64()
            .unwrap()
            > 16.0
    );
    assert_eq!(result["windows"][0]["remaining_sum_percent"], 80.0);
    assert_eq!(result["windows"][0]["partial"], true);
    assert_eq!(
        result["windows"][0]["best_backend_id"],
        result["accounts"][0]["backend_id"]
    );
    assert!(!result.to_string().contains("first"));
}

#[test]
fn pool_rejects_invalid_or_missing_inventory() {
    for body in [
        json!({}),
        json!({"schema":"other","providers":[]}),
        json!({"schema":"ocx.quota-pool/1","providers":[]}),
    ] {
        assert!(parse_pool(&body, 0).is_none());
    }
}

#[test]
fn pool_keeps_valid_accounts_when_one_entry_is_malformed() {
    let body = json!({"schema":"ocx.quota-pool/1","providers":[{"provider":"openai","accounts":[
        {"state":"available","windows":[]}, {"accountRef":"valid","state":"unknown"}
    ]}]});
    let result = parse_pool(&body, 0).unwrap();
    assert_eq!(result["accounts"].as_array().unwrap().len(), 1);
    assert_eq!(result["inventory_partial"], true);
}

#[test]
fn pool_keeps_count_units_separate_from_percentages() {
    let body = json!({"schema":"ocx.quota-pool/1","providers":[{"provider":"openai","accounts":[
        {"accountRef":"a","state":"available","windows":[{"id":"5h","used":3,"limit":10,"unit":"requests","observedAt":"1970-01-01T00:00:01Z","resetsAt":"1970-01-01T01:00:01Z"}]},
        {"accountRef":"b","state":"available","windows":[{"id":"5h","usedPercent":50,"observedAt":"1970-01-01T00:00:01Z","resetsAt":"1970-01-01T01:00:01Z"}]}
    ]}]});
    let result = parse_pool(&body, 1000).unwrap();
    for (unit, expected) in [("percent", 50.0), ("requests", 7.0)] {
        let row = result["windows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["unit"] == unit)
            .unwrap();
        assert_eq!(row["remaining_sum"], expected);
    }
    assert_eq!(
        result["accounts"][0]["windows"][0]["remaining_per_hour"],
        7.0
    );
}

#[test]
fn insufficient_balance_excludes_fresh_windows_from_ocx_summary_not_account_detail() {
    let now = 1000;
    let mut body = json!({"schema":"ocx.quota-pool/1","providers":[{"provider":"openai","accounts":[
        {"accountRef":"blocked-rich","state":"credits_exhausted","windows":[
            {"id":"5h","usedPercent":5,"observedAt":"1970-01-01T00:00:01Z","resetsAt":"1970-01-01T01:00:01Z"}]},
        {"accountRef":"blocked-spent","state":"insufficient_balance","windows":[
            {"id":"5h","usedPercent":95,"observedAt":"1970-01-01T00:00:01Z","resetsAt":"1970-01-01T01:00:01Z"}]},
        {"accountRef":"healthy","state":"available","windows":[
            {"id":"5h","usedPercent":40,"observedAt":"1970-01-01T00:00:01Z","resetsAt":"1970-01-01T02:00:01Z"}]}
    ]}]});
    let result = parse_pool(&body, now).unwrap();
    for (index, used) in [(0, 5.0), (1, 95.0)] {
        let row = &result["accounts"][index];
        assert_eq!(row["error_class"], "insufficient_balance");
        assert_eq!(row["eligible"], false);
        assert_eq!(row["windows"][0]["state"], "reported");
        assert_eq!(row["windows"][0]["used_percent"], used);
    }
    assert_eq!(result["state"], "reported");
    assert_eq!(result["used_percent"], 40.0);
    assert_eq!(result["reset_at"], 7201);
    assert_eq!(result["windows"][0]["remaining_sum_percent"], 60.0);
    assert_eq!(
        result["windows"][0]["best_backend_id"],
        result["accounts"][2]["backend_id"]
    );
    // If the only fresh windows are from balance-blocked accounts, there is
    // no usable headline/summary, but the individual observations still exist.
    body["providers"][0]["accounts"]
        .as_array_mut()
        .unwrap()
        .pop();
    let blocked = parse_pool(&body, now).unwrap();
    assert_eq!(blocked["state"], "unknown");
    assert_eq!(blocked["error_class"], "insufficient_balance");
    assert!(blocked["used_percent"].is_null());
    assert!(blocked["windows"].as_array().unwrap().is_empty());
    assert_eq!(
        blocked["accounts"][0]["windows"][0]["remaining_percent"],
        95.0
    );
}
