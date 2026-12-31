use super::*;

const NOW: i64 = 1_798_515_306_077;
const MIN: i64 = 60 * 1000;
const WEEK_END: i64 = 1_799_105_201;

fn file(observed_ms: i64, windows: Value) -> Value {
    json!({"observed_ms": observed_ms, "provider": "codex",
        "accounts": [{"id": "pro100", "plan_type": "prolite", "windows": windows}]})
}

fn week(observed_ms: i64, reset_at: i64) -> Value {
    json!({"window": "weekly", "limit_window_seconds": 604800, "used_percent": 4,
        "reset_at": reset_at, "observed_ms": observed_ms})
}

#[test]
fn what_a_file_adds_depends_on_its_age_and_shape() {
    let session = |observed_ms: i64| json!({"window": "session", "limit_window_seconds": 18000,
        "used_percent": 30, "reset_at": NOW / 1000 + 3600, "observed_ms": observed_ms});
    // (case, file, Ok(window names) or the reason)
    for (case, input, expected) in [
        ("fresh", file(NOW - MIN, json!([week(NOW - MIN, WEEK_END)])), Ok(vec!["weekly"])),
        ("file older than ten minutes", file(NOW - 11 * MIN, json!([week(NOW - 11 * MIN, WEEK_END)])), Err("stale")),
        ("future time", file(NOW + 60 * MIN, json!([week(NOW, WEEK_END)])), Err("future_time")),
        ("small clock skew", file(NOW + 30_000, json!([week(NOW, WEEK_END)])), Ok(vec!["weekly"])),
        ("no time", json!({"provider": "codex", "accounts": []}), Err("no_observed_ms")),
        ("no provider", json!({"observed_ms": NOW, "accounts": []}), Err("no_provider")),
        ("old week that has not ended stays",
            file(NOW - MIN, json!([week(NOW - 3 * 60 * MIN, WEEK_END), session(NOW - 3 * 60 * MIN)])), Ok(vec!["weekly"])),
        ("fresh session stays", file(NOW, json!([session(NOW), week(NOW, WEEK_END)])), Ok(vec!["session", "weekly"])),
        ("ended week goes", file(NOW, json!([week(NOW - 3 * 60 * MIN, NOW / 1000 - 1)])), Err("no_valid_window")),
        ("percent out of range", file(NOW, json!([{"window": "weekly", "used_percent": 140}])), Err("no_valid_window")),
    ] {
        let names = accounts(&input, NOW).map(|(provider, rows)| {
            assert_eq!(provider, "codex", "{case}");
            assert_eq!(rows[0]["backend_id"], "file-pro100", "{case}");
            rows[0]["windows"].as_array().unwrap().iter()
                .map(|w| w["window"].as_str().unwrap().to_owned()).collect::<Vec<_>>()
        });
        let expected = expected.map(|v: Vec<&str>| v.into_iter().map(str::to_owned).collect::<Vec<_>>());
        assert_eq!(names, expected, "{case}");
    }
    let (_, rows) = accounts(&file(NOW - MIN, json!([week(NOW - 3 * 60 * MIN, WEEK_END)])), NOW).unwrap();
    assert_eq!(rows[0]["windows"][0]["age_seconds"], 3 * 60 * 60);
}

#[test]
fn a_direct_reading_of_the_same_account_wins() {
    let (_, rows) = accounts(&file(NOW, json!([week(NOW, WEEK_END)])), NOW).unwrap();
    let plain = json!({"provider": "codex", "plan_type": "pro", "backend_id": "main", "used_percent": 7,
        "windows": [{"window": "primary_window", "used_percent": 7, "reset_at": WEEK_END + 99_999}]});
    let joined = join(plain.clone(), &rows);
    assert_eq!(joined["used_percent"], 7);
    assert_eq!(joined["windows"], plain["windows"]);
    let ids: Vec<_> = joined["accounts"].as_array().unwrap().iter().map(|a| a["backend_id"].clone()).collect();
    assert_eq!(ids, [json!("main"), json!("file-pro100")]);
    // Read directly in the same pass: same plan, reset five minutes apart.
    let direct = json!({"provider": "codex", "accounts": [
        {"backend_id": "main", "plan_type": "Pro"},
        {"backend_id": "ocx-1", "plan_type": "Pro Lite", "windows": [{"reset_at": WEEK_END - 300}]}]});
    assert_eq!(join(direct.clone(), &rows), direct);
    // The same file twice adds the account once.
    let twice = [rows.clone(), rows].concat();
    assert_eq!(join(plain, &twice)["accounts"].as_array().unwrap().len(), 2);
}

#[test]
fn a_journal_line_only_when_a_file_changes() {
    let map = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect()
    };
    let before = map(&[("a.json", "ok"), ("b.json", "stale")]);
    assert!(changes(&before, &before).is_empty());
    assert_eq!(changes(&before, &map(&[("a.json", "broken")])),
        ["limit-readings: a.json: broken", "limit-readings: b.json: gone"]);
}

#[test]
fn only_small_fresh_regular_files_are_read() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, body: &str| std::fs::write(dir.path().join(name), body).unwrap();
    write("good.json", &file(NOW - MIN, json!([week(NOW - MIN, WEEK_END)])).to_string());
    write("old.json", &file(NOW - 11 * MIN, json!([week(NOW - 11 * MIN, WEEK_END)])).to_string());
    write("future.json", &file(NOW + 60 * MIN, json!([week(NOW, WEEK_END)])).to_string());
    write("broken.json", "{\"observed_ms\":");
    write("big.json", &" ".repeat(17 * 1024));
    write("notes.txt", "ignored");
    std::fs::create_dir(dir.path().join("folder.json")).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.path().join("good.json"), dir.path().join("link.json")).unwrap();
    let outcomes: BTreeMap<String, Result<usize, &str>> = read(dir.path(), NOW, &mut Default::default())
        .into_iter()
        .map(|(name, o)| (name, o.map(|(_, rows)| rows.len())))
        .collect();
    assert_eq!(outcomes["good.json"], Ok(1));
    assert_eq!(outcomes["old.json"], Err("stale"));
    assert_eq!(outcomes["future.json"], Err("future_time"));
    assert_eq!(outcomes["broken.json"], Err("broken"));
    assert_eq!(outcomes["big.json"], Err("unreadable_or_too_big"));
    assert_eq!(outcomes["folder.json"], Err("unreadable_or_too_big"));
    #[cfg(unix)]
    assert_eq!(outcomes["link.json"], Err("unreadable_or_too_big"));
    assert!(!outcomes.contains_key("notes.txt"));
    assert!(read(&dir.path().join("missing"), NOW, &mut Default::default()).is_empty());
}

#[test]
fn the_mail_of_an_account_goes_to_the_names_and_not_into_the_row() {
    let file = json!({"observed_ms": NOW, "provider": "codex", "accounts": [{"id": "pro100", "email": "me@mail.example", "plan_type": "prolite",
        "windows": [{"window": "weekly", "used_percent": 4, "reset_at": NOW / 1000 + 9}]}]});
    assert_eq!(mails(&file), [("codex:file-pro100".to_owned(), "me@mail.example".to_owned())].into());
    let (_, rows) = accounts(&file, NOW).unwrap();
    assert!(!json!(rows).to_string().contains('@'));
}
