//! Closing stale callback outbox rows on a real tempdir database: a dry run
//! writes nothing, `apply` closes exactly the stale rows, a row bumped by a
//! concurrent writer between plan and apply is still closed on its new revision,
//! a row whose attempt log pushes its closed form over 64 KiB is closed after
//! the log is truncated, and a rerun is a no-op.
use herder::{
    application::completion::{
        ApplyPolicy, StalePolicy, apply_plan, plan_stale, read_rows, stale_report,
    },
    store::Writer,
};
use serde_json::{Value, json};
use std::time::Duration;

const SCOPE: &str = "completion-outbox-v1";
const DAY: u64 = 24 * 60 * 60 * 1000;
const NOW: u64 = 10 * DAY;

fn seed(
    writer: &mut Writer,
    key: &str,
    created_at: Option<u64>,
    attempts: u64,
    error: Option<&str>,
    finished: bool,
) {
    let attempt_log: Vec<Value> = error
        .map(|error| {
            json!({"attempt": attempts, "started_at": 1, "finished_at": 2, "outcome": "retrying", "error": error})
        })
        .into_iter()
        .collect();
    seed_with_log(writer, key, created_at, attempts, attempt_log, finished);
}

/// A transient-error row with 477 attempts. The stored row is just under 64 KiB,
/// and adding the closed receipt pushes it over the store limit. The first entry
/// carries extra padding so the total lands in that window.
fn oversized_log() -> Vec<Value> {
    (1..=477_u64)
        .map(|attempt| {
            let padding = if attempt == 1 { 57 + 420 } else { 57 };
            json!({"attempt": attempt, "started_at": 1, "finished_at": 2, "outcome": "retrying", "error": "e".repeat(padding)})
        })
        .collect()
}

fn seed_with_log(
    writer: &mut Writer,
    key: &str,
    created_at: Option<u64>,
    attempts: u64,
    attempt_log: Vec<Value>,
    finished: bool,
) {
    let record = json!({
        "item": {
            "child": "child",
            "parent": "claude-web:session_probe",
            "event_id": key,
            "request_key": key,
            "payload": {"message": "private body"}
        },
        "created_at": created_at,
        "attempts": attempts,
        "ready_at": 0,
        "finished": finished,
        "cloud_dispatch_unsettled": null,
        "receipt": null,
        "attempt_log": attempt_log,
    });
    writer
        .put_setting_once(SCOPE, key, &record.to_string(), "1")
        .unwrap();
}

#[test]
fn dry_run_then_apply_closes_only_stale_rows_and_rerun_is_a_noop() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.sqlite");
    let mut writer = Writer::create_file(&path).unwrap();
    seed(
        &mut writer,
        "fresh-transient",
        Some(NOW - DAY),
        3,
        Some("cloud_send_failed"),
        false,
    );
    seed(
        &mut writer,
        "old-transient",
        Some(NOW - 4 * DAY),
        3,
        Some("cloud_send_failed"),
        false,
    );
    seed(
        &mut writer,
        "no-created-at",
        None,
        1,
        Some("cloud_profile_unauthenticated"),
        false,
    );
    seed(
        &mut writer,
        "probe",
        Some(NOW - DAY),
        2400,
        Some("no_callback_route"),
        false,
    );
    seed(&mut writer, "delivered", Some(NOW - 9 * DAY), 1, None, true);
    seed(
        &mut writer,
        "raced",
        Some(NOW - 4 * DAY),
        3,
        Some("cloud_send_failed"),
        false,
    );
    seed_with_log(
        &mut writer,
        "oversized-log",
        Some(NOW - 4 * DAY),
        477,
        oversized_log(),
        false,
    );
    let stored_raw = writer.get_setting(SCOPE, "oversized-log").unwrap().unwrap();
    // Stored within the store limit, closed form (about 120 bytes larger) over it.
    assert!(stored_raw.len() <= 65_536 && stored_raw.len() > 65_400);
    let policy = StalePolicy::default();
    let apply_policy = ApplyPolicy {
        max_attempts: 5,
        backoff: Duration::ZERO,
    };

    // Dry run: the plan names five rows and nothing is written.
    let rows = read_rows(&writer).unwrap();
    let plan = plan_stale(&rows, NOW, &policy);
    let dry = stale_report(&plan, None);
    assert_eq!(dry["mode"], "dry-run");
    assert_eq!(
        (
            dry["rows"].as_u64(),
            dry["kept"].as_u64(),
            dry["stale"].as_u64()
        ),
        (Some(7), Some(2), Some(5))
    );
    assert_eq!(dry["closed"], 0);
    let before = read_rows(&writer).unwrap();
    assert_eq!(plan_stale(&before, NOW, &policy).closes.len(), 5);

    // A concurrent writer bumps the revision of a planned row once, between plan and apply.
    let raced_revision = rows
        .iter()
        .find(|row| row.key == "raced")
        .map(|row| row.revision)
        .unwrap();
    let raced_raw = rows
        .iter()
        .find(|row| row.key == "raced")
        .map(|row| row.raw.clone())
        .unwrap();
    assert!(
        writer
            .compare_and_set_setting(SCOPE, "raced", raced_revision, &raced_raw, "2")
            .unwrap()
    );

    // Apply: the raced row loses its first compare-and-set, is re-read and closed
    // on the new revision. All five stale rows become finished with a stale receipt.
    let applied = apply_plan(&mut writer, &plan, NOW, &policy, &apply_policy);
    assert_eq!(applied.closed, 5);
    assert_eq!(applied.skipped_changed, 0);
    assert_eq!(applied.conflict_exhausted, 0);
    assert_eq!(applied.errors, 0);
    let oversized: Value =
        serde_json::from_str(&writer.get_setting(SCOPE, "oversized-log").unwrap().unwrap())
            .unwrap();
    assert_eq!(oversized["finished"], true);
    assert_eq!(oversized["receipt"]["reason"], "stale");
    assert_eq!(oversized["attempt_log"].as_array().map(Vec::len), Some(20));
    assert_eq!(oversized["attempt_log_truncated"], 457);
    let raced: Value =
        serde_json::from_str(&writer.get_setting(SCOPE, "raced").unwrap().unwrap()).unwrap();
    assert_eq!(raced["finished"], true);
    assert_eq!(raced["receipt"]["reason"], "stale");
    let closed: Value =
        serde_json::from_str(&writer.get_setting(SCOPE, "probe").unwrap().unwrap()).unwrap();
    assert_eq!(closed["finished"], true);
    assert_eq!(closed["receipt"]["reason"], "stale");
    let kept: Value = serde_json::from_str(
        &writer
            .get_setting(SCOPE, "fresh-transient")
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(kept["finished"], false);

    // Rerun: nothing left to close, and applying the empty plan changes nothing.
    let rerun = plan_stale(&read_rows(&writer).unwrap(), NOW, &policy);
    assert_eq!(stale_report(&rerun, None)["stale"], 0);
    assert_eq!(
        apply_plan(&mut writer, &rerun, NOW, &policy, &apply_policy).closed,
        0
    );
}
