use super::*;

const NOW: i64 = 1_797_400_000_000; // 2026-12-16T05:46:40Z

#[test]
fn spending_rate_is_per_hour_until_reset() {
    for (left, reset, now, expected) in [
        (50.0, Some(3_600_000), 0, Some(50.0)),
        (20.0, Some(7_200_000), 0, Some(10.0)),
        (0.0, Some(3_600_000), 0, Some(0.0)),
        (50.0, None, 0, None),
        (50.0, Some(0), 0, None),
        (50.0, Some(-1), 0, None),
        (f64::MAX, Some(1), 0, None),
        (-1.0, Some(1), 0, None),
    ] {
        assert_eq!(remaining_percent_per_hour(left, reset, now), expected);
    }
}

#[test]
fn sum_account_remaining_percent() {
    for (values, expected) in [
        (vec![], 0.0),
        (vec![0.0, 100.0], 100.0),
        (vec![10.0, 80.0], 90.0),
    ] {
        let rows: Vec<_> = values
            .iter()
            .enumerate()
            .map(|(i, v)| (i.to_string(), *v))
            .collect();
        assert_eq!(remaining_sum(&rows), expected);
    }
}

#[test]
fn pick_most_remaining_unblocked_account() {
    for (rows, blocked, expected) in [
        (vec![], vec![], None),
        (vec![("a", 20.0), ("b", 90.0)], vec![], Some("b")),
        (vec![("a", 20.0), ("b", 90.0)], vec!["b"], Some("a")),
        (vec![("a", 80.0)], vec!["a"], None),
    ] {
        let rows: Vec<_> = rows
            .into_iter()
            .map(|(id, used)| (id.to_owned(), used))
            .collect();
        let blocked = blocked.into_iter().map(str::to_owned).collect();
        assert_eq!(best_account(&rows, &blocked).as_deref(), expected);
    }
}

fn stamp(ms: i64) -> String {
    DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339()
}
fn acct(id: &str, status: &str) -> Account {
    Account {
        id: id.into(),
        status: Some(status.into()),
    }
}
fn snap(id: &str, key: &str, left: f64, age_ms: i64, reset_in_ms: i64) -> Snapshot {
    Snapshot {
        connection_id: id.into(),
        window_key: key.into(),
        remaining_percent: Some(left),
        exhausted: false,
        next_reset_at: Some(stamp(NOW + reset_in_ms)),
        created_at: stamp(NOW - age_ms),
    }
}

#[test]
fn no_router_account_leaves_the_plan_reading_alone() {
    assert_eq!(summarize("glm", &[], &[], NOW), None);
    let direct = json!({"provider":"glm","state":"unknown","error_class":"no_active_plan"});
    assert_eq!(merge(direct.clone(), None), direct);
}

#[test]
fn pool_reports_mean_use_and_earliest_reset_per_window() {
    let accounts = [acct("a", "active"), acct("b", "active")];
    let snaps = [
        snap("a", "session", 91., 60_000, 1_000_000),
        snap("a", "weekly", 68., 60_000, 9_000_000),
        snap("b", "session (5h)", 99., 60_000, 5_000_000),
        snap("b", "weekly (7d)", 99., 60_000, 8_000_000),
    ];
    let v = summarize("glm", &accounts, &snaps, NOW).unwrap();
    assert_eq!(v["state"], "reported");
    assert_eq!(v["source"], "omniroute");
    assert_eq!(v["limit_reached"], false);
    assert_eq!(v["used_percent"], 5.0); // mean of 9 and 1
    assert_eq!(v["reset_at"], (NOW + 1_000_000) / 1000);
    let weekly = v["windows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|w| w["window"] == "weekly")
        .unwrap();
    assert_eq!(weekly["used_percent"], 16.5);
    assert_eq!(weekly["reset_at"], (NOW + 8_000_000) / 1000);
    assert_eq!(weekly["accounts"], 2);
    assert_eq!(weekly["remaining_sum_percent"], 167.0);
    // The session window has the most left on account "b" (99% vs 91%).
    assert_eq!(v["remaining_sum_percent"], 190.0);
    assert_eq!(v["best_backend_id"], v["accounts"][1]["backend_id"]);
    // Accounts are opaque: no connection id leaks.
    let text = v.to_string();
    assert!(
        !text.contains("\"a\"")
            && v["accounts"][0]["backend_id"]
                .as_str()
                .unwrap()
                .starts_with("omni-")
    );
}

#[test]
fn stale_or_passed_windows_are_not_facts() {
    let accounts = [acct("a", "active")];
    for (age, reset_in) in [(FRESH_MS + 1, 1_000_000), (60_000, -1)] {
        let v = summarize(
            "glm",
            &accounts,
            &[snap("a", "session", 50., age, reset_in)],
            NOW,
        )
        .unwrap();
        assert_eq!(v["state"], "unknown", "age {age} reset {reset_in}");
        assert_eq!(v["error_class"], "no_fresh_account_snapshot");
        assert!(v["used_percent"].is_null());
    }
}

#[test]
fn the_newest_snapshot_of_a_window_wins() {
    let accounts = [acct("a", "active")];
    let snaps = [
        snap("a", "session", 10., 120_000, 1_000_000),
        snap("a", "session (5h)", 70., 30_000, 1_000_000),
    ];
    let v = summarize("glm", &accounts, &snaps, NOW).unwrap();
    assert_eq!(v["used_percent"], 30.0);
}

#[test]
fn router_test_status_names_the_reason_when_no_window_is_fresh() {
    let cases = [
        (vec![acct("a", "expired")], "auth"),
        (vec![acct("a", "credits_exhausted")], "insufficient_balance"),
        (vec![acct("a", "error")], "provider_error"),
        (vec![acct("a", "active")], "no_fresh_account_snapshot"),
        (
            vec![acct("a", "expired"), acct("b", "credits_exhausted")],
            "no_fresh_account_snapshot",
        ),
    ];
    for (accounts, want) in cases {
        let v = summarize("minimax", &accounts, &[], NOW).unwrap();
        assert_eq!(v["state"], "unknown");
        assert_eq!(v["error_class"], want, "{accounts:?}");
        assert_eq!(v["accounts"].as_array().unwrap().len(), accounts.len());
    }
}

#[test]
fn the_pool_is_limited_only_when_every_reported_account_is() {
    let accounts = [acct("a", "active"), acct("b", "active")];
    let mut spent = snap("a", "session", 0., 60_000, 1_000_000);
    let v = summarize(
        "glm",
        &accounts,
        &[spent.clone(), snap("b", "session", 40., 60_000, 1_000_000)],
        NOW,
    )
    .unwrap();
    assert_eq!(v["limit_reached"], false);
    assert_eq!(v["windows"][0]["exhausted_accounts"], 1);
    assert_eq!(v["best_backend_id"], v["accounts"][1]["backend_id"]);
    spent.connection_id = "b".into();
    spent.exhausted = true;
    spent.remaining_percent = Some(3.);
    let v = summarize(
        "glm",
        &accounts,
        &[snap("a", "session", 0., 60_000, 1_000_000), spent],
        NOW,
    )
    .unwrap();
    assert_eq!(v["limit_reached"], true);
    assert!(v["best_backend_id"].is_null());
}

#[test]
fn an_account_without_a_fresh_window_leaves_the_pool_limit_unknown() {
    let spent = snap("a", "session", 0., 60_000, 1_000_000);
    let unread = [acct("a", "active"), acct("b", "active")];
    assert!(summarize("glm", &unread, &[spent.clone()], NOW).unwrap()["limit_reached"].is_null());
    assert_eq!(
        summarize("glm", &unread, &[spent.clone()], NOW).unwrap()["windows"][0]["partial"],
        true
    );
    let dead_key = [acct("a", "active"), acct("b", "expired")];
    assert_eq!(
        summarize("glm", &dead_key, &[spent], NOW).unwrap()["limit_reached"],
        true
    );
}

#[test]
fn the_pick_skips_an_account_spent_in_any_window() {
    let accounts = [acct("a", "active"), acct("b", "active")];
    let snaps = [
        snap("a", "session", 99., 60_000, 1_000_000),
        snap("a", "weekly", 0., 60_000, 9_000_000),
        snap("b", "session", 50., 60_000, 1_000_000),
        snap("b", "weekly", 50., 60_000, 9_000_000),
    ];
    let v = summarize("glm", &accounts, &snaps, NOW).unwrap();
    assert_eq!(v["best_backend_id"], v["accounts"][1]["backend_id"]);
    assert_eq!(v["limit_reached"], false);
}

#[test]
fn the_pick_skips_accounts_with_invalid_credentials_or_empty_balance() {
    for status in ["expired", "credits_exhausted"] {
        let accounts = [acct("a", status), acct("b", "active")];
        let snaps = [
            snap("a", "session", 99., 60_000, 1_000_000),
            snap("b", "session", 40., 60_000, 1_000_000),
        ];
        let result = summarize("glm", &accounts, &snaps, NOW).unwrap();
        assert_eq!(
            result["best_backend_id"],
            result["accounts"][1]["backend_id"]
        );
        assert_eq!(
            result["accounts"][0]["error_class"],
            if status == "expired" {
                "auth"
            } else {
                "insufficient_balance"
            }
        );
    }
}

#[test]
fn the_pick_falls_back_to_another_window_with_an_unspent_account() {
    let accounts = [acct("a", "active"), acct("b", "active")];
    let snaps = [
        snap("a", "session", 99., 60_000, 1_000_000),
        snap("a", "weekly", 0., 60_000, 9_000_000),
        snap("b", "weekly", 50., 60_000, 9_000_000),
    ];
    let v = summarize("glm", &accounts, &snaps, NOW).unwrap();
    assert_eq!(v["best_backend_id"], v["accounts"][1]["backend_id"]);
    assert_eq!(v["used_percent"], 1.0);
}

#[test]
fn merge_prefers_a_reporting_plan_api_then_the_router_pool() {
    let pool_ok = json!({"provider":"glm","state":"reported","source":"omniroute","accounts":[{"backend_id":"omni-1"}]});
    let pool_unknown = json!({"provider":"glm","state":"unknown","error_class":"auth","accounts":[{"backend_id":"omni-1"}]});
    let direct_ok = json!({"provider":"glm","state":"reported","used_percent":3.0});
    let direct_err = json!({"provider":"glm","state":"unknown","error_class":"no_active_plan"});

    let mut pool_full = pool_ok.clone();
    pool_full["remaining_sum_percent"] = json!(180.0);
    let v = merge(direct_ok.clone(), Some(pool_full));
    assert_eq!(
        (v["source"].as_str(), v["used_percent"].as_f64()),
        (Some("plan_api"), Some(3.0))
    );
    assert_eq!(v["accounts"][0]["backend_id"], "omni-1");
    assert_eq!(v["pool"]["remaining_sum_percent"], 180.0);

    let v = merge(direct_err.clone(), Some(pool_ok));
    assert_eq!(
        (v["source"].as_str(), v["state"].as_str()),
        (Some("omniroute"), Some("reported"))
    );
    assert_eq!(v["plan_api_error"], "no_active_plan");

    let v = merge(direct_err, Some(pool_unknown));
    assert_eq!(
        (v["state"].as_str(), v["error_class"].as_str()),
        (Some("unknown"), Some("no_active_plan"))
    );
    assert_eq!(v["accounts"][0]["backend_id"], "omni-1");
}

#[test]
fn merge_keeps_live_account_rows_on_a_reporting_snapshot_pool() {
    let pool_ok = json!({"provider":"glm","state":"reported","source":"omniroute","accounts":[{"backend_id":"omni-1"}]});
    let direct_live = json!({"provider":"glm","state":"unknown","error_class":"auth",
        "accounts":[{"backend_id":"key-1","state":"unknown","error_class":"auth"}]});
    let v = merge(direct_live, Some(pool_ok));
    assert_eq!(v["state"], "reported");
    assert_eq!(v["plan_api_error"], "auth");
    // The snapshot rows describe the same keys; the live rows are fresher.
    assert_eq!(v["accounts"][0]["backend_id"], "key-1");
    assert_eq!(v["accounts"][0]["error_class"], "auth");
}

#[test]
fn load_reads_only_active_accounts_of_the_provider() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE provider_connections(id TEXT, provider TEXT, is_active INTEGER, test_status TEXT, priority INTEGER, api_key TEXT);
         CREATE TABLE quota_snapshots(id INTEGER PRIMARY KEY, provider TEXT, connection_id TEXT, window_key TEXT,
           remaining_percentage REAL, is_exhausted INTEGER, next_reset_at TEXT, window_duration_ms INTEGER, raw_data TEXT, created_at TEXT);
         INSERT INTO provider_connections VALUES('a','glm',1,'active',1,'secret'),('b','glm',0,'active',2,'secret'),('c','zcode',1,'active',1,'secret');
         INSERT INTO quota_snapshots(provider,connection_id,window_key,remaining_percentage,is_exhausted,next_reset_at,created_at) VALUES
           ('glm','a','session',80,0,'2026-12-16T12:00:00Z','2026-12-16T05:40:00Z'),
           ('glm','a','session',70,0,'2026-12-16T12:00:00Z','2026-12-16T05:45:00Z'),
           ('glm','b','session',10,0,'2026-12-16T12:00:00Z','2026-12-16T05:45:00Z');",
    )
    .unwrap();
    let (accounts, snaps) = load(&db, "glm").unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(snaps.len(), 1);
    assert_eq!(snaps[0].remaining_percent, Some(70.));
    let v = summarize("glm", &accounts, &snaps, NOW).unwrap();
    assert_eq!(v["used_percent"], 30.0);
    assert!(!v.to_string().contains("secret"));
}

#[test]
fn exhausted_short_window_blocks_account_across_fresh_windows() {
    let accounts = [acct("a", "active"), acct("b", "active")];
    for (left, age, blocked) in [
        (0., 60_000, true),
        (-5., 60_000, true),
        (0., 900_001, false),
    ] {
        let snaps = [
            snap("a", "session", left, age, 1_000_000),
            snap("a", "weekly", 95., 60_000, 9_000_000),
            snap("b", "session", 60., 60_000, 1_000_000),
            snap("b", "weekly", 50., 60_000, 9_000_000),
        ];
        let v = summarize("glm", &accounts, &snaps, NOW).unwrap();
        let windows = v["windows"].as_array().unwrap();
        let short = windows.iter().find(|w| w["window"] == "session").unwrap();
        let long = windows.iter().find(|w| w["window"] == "weekly").unwrap();
        assert_eq!(short["best_backend_id"], v["accounts"][1]["backend_id"]);
        assert_eq!(
            long["best_backend_id"],
            v["accounts"][usize::from(blocked)]["backend_id"]
        );
        assert_eq!(long["used_percent"], 27.5);
        assert_eq!(long["remaining_sum_percent"], 145.);
        assert_eq!(short["accounts"], if blocked { 2 } else { 1 });
        assert_eq!(
            short["used_percent"],
            if blocked { (140. - left) / 2. } else { 40. }
        );
    }
}

#[test]
fn insufficient_balance_aliases_preserve_windows_without_entering_pool() {
    for status in ["credits_exhausted", "insufficient_balance"] {
        let accounts = [acct("a", status), acct("b", "active")];
        let snaps = [
            snap("a", "session", 99., 60_000, 1_000_000),
            snap("b", "session", 40., 60_000, 2_000_000),
        ];
        let result = summarize("glm", &accounts, &snaps, NOW).unwrap();
        assert_eq!(
            result["accounts"][0]["error_class"], "insufficient_balance",
            "{status}"
        );
        assert_eq!(
            result["accounts"][0]["windows"][0]["remaining_percent"],
            99.0
        );
        assert_eq!(result["windows"][0]["accounts"], 1);
        assert_eq!(result["windows"][0]["remaining_sum_percent"], 40.0);
        assert_eq!(result["windows"][0]["used_percent"], 60.0);
        assert_eq!(result["windows"][0]["reset_at"], (NOW + 2_000_000) / 1000);
        assert_eq!(
            result["best_backend_id"],
            result["accounts"][1]["backend_id"]
        );
        assert_eq!(result["remaining_sum_percent"], 40.0);

        let only = summarize("glm", &accounts[..1], &snaps[..1], NOW).unwrap();
        assert_eq!(only["state"], "unknown");
        assert_eq!(only["error_class"], "insufficient_balance");
        assert!(only["windows"].as_array().unwrap().is_empty());
        assert!(only["best_backend_id"].is_null());
        assert_eq!(only["accounts"][0]["windows"][0]["remaining_percent"], 99.0);
    }
}

#[test]
fn balance_status_class_only_accepts_explicit_aliases() {
    for (status, expected) in [
        (Some("credits_exhausted"), true),
        (Some("insufficient_balance"), true),
        (Some("auth"), false),
        (Some("exhausted"), false),
        (Some("balance_unavailable"), false),
        (None, false),
    ] {
        assert_eq!(is_insufficient_balance(status), expected);
    }
}

#[test]
fn wal_probe_refreshes_connection_fields_and_attributes_in_place_snapshot_edits() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("storage.sqlite");
    let writer = Connection::open(&file).unwrap();
    writer.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE provider_connections (id TEXT, test_status TEXT, priority INTEGER,
            provider TEXT, is_active INTEGER, email TEXT, name TEXT);
         CREATE TABLE quota_snapshots (id INTEGER PRIMARY KEY, provider TEXT, connection_id TEXT,
            window_key TEXT, remaining_percentage REAL, is_exhausted INTEGER, next_reset_at TEXT, created_at TEXT);
         CREATE TABLE call_logs (id INTEGER PRIMARY KEY);
         INSERT INTO provider_connections VALUES
            ('a', 'active', 1, 'glm', 1, '', 'old@example.com'),
            ('b', 'active', 2, 'glm', 1, '', '');
         INSERT INTO quota_snapshots VALUES (1, 'glm', 'a', 'session', 90, 0, NULL, '2026-12-30');",
    ).unwrap();
    let memo = Memo::new("test");
    let now = Instant::now();
    let period = Duration::from_secs(60);
    let read = |s| read_store(&memo, &file, "glm", period, now + Duration::from_secs(s)).unwrap();
    let key = format!("glm:{}", backend_id("omni", "a"));
    assert_eq!(read(0).0[0].id, "a");
    assert_eq!(
        read(0).2.get(&key).map(String::as_str),
        Some("old@example.com")
    );
    writer
        .execute_batch("UPDATE provider_connections SET name='new@example.com' WHERE id='a'")
        .unwrap();
    assert_eq!(
        read(1).2.get(&key).map(String::as_str),
        Some("new@example.com")
    );
    writer
        .execute_batch("UPDATE provider_connections SET email='direct@example.com' WHERE id='a'")
        .unwrap();
    assert_eq!(
        read(2).2.get(&key).map(String::as_str),
        Some("direct@example.com")
    );
    writer
        .execute_batch("UPDATE provider_connections SET priority=3 WHERE id='a'")
        .unwrap();
    assert_eq!(read(3).0[0].id, "b");
    writer
        .execute_batch("UPDATE provider_connections SET test_status='auth' WHERE id='a'")
        .unwrap();
    assert_eq!(read(4).0[1].status.as_deref(), Some("auth"));

    writer
        .execute_batch("UPDATE quota_snapshots SET remaining_percentage=25 WHERE id=1")
        .unwrap();
    for seconds in 5..64 {
        writer
            .execute_batch("INSERT INTO call_logs DEFAULT VALUES")
            .unwrap();
        assert_eq!(read(seconds).1[0].remaining_percent, Some(90.0));
    }
    writer
        .execute_batch("INSERT INTO call_logs DEFAULT VALUES")
        .unwrap();
    assert_eq!(read(64).1[0].remaining_percent, Some(25.0));
    assert_eq!(memo.reconcile_changes(), 1);
    writer
        .execute_batch("INSERT INTO call_logs DEFAULT VALUES")
        .unwrap();
    assert_eq!(read(65).1[0].remaining_percent, Some(25.0));
    assert_eq!(memo.reconcile_changes(), 1);
}
