//! Intent store tests.

use super::super::Writer;
use super::types::*;
use rusqlite::Result;

#[test]
fn event_admission_is_durable_idempotent_and_payload_bound() -> Result<()> {
    let path = std::env::temp_dir().join(format!(
        "herder-event-admission-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());
    let mut writer = Writer::create_file(&path).map_err(|_| rusqlite::Error::InvalidQuery)?;
    assert_eq!(
        writer.admit_event_once("completion:p", "event-1", "hash-a", "t1")?,
        EventAdmission::Admitted
    );
    drop(writer);
    let mut restarted = Writer::open_file(&path)?;
    assert_eq!(
        restarted.admit_event_once("completion:p", "event-1", "hash-a", "t2")?,
        EventAdmission::AlreadyAdmitted
    );
    assert_eq!(
        restarted.admit_event_once("completion:p", "event-1", "hash-b", "t3")?,
        EventAdmission::Conflict
    );
    Ok(())
}

#[test]
fn owner_automation_key_is_durable_and_rejects_changed_rule_payload() -> Result<()> {
    let path = std::env::temp_dir().join(format!(
        "herder-automation-rule-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());
    let mut writer = Writer::create_file(&path).map_err(|_| rusqlite::Error::InvalidQuery)?;
    assert_eq!(
        writer.put_setting_once(
            "automation:owner",
            "rule:request-hash",
            "parent-a-child-a-message-a",
            "t1"
        )?,
        SettingAdmission::Stored
    );
    drop(writer);
    let mut restarted = Writer::open_file(&path)?;
    assert_eq!(
        restarted.put_setting_once(
            "automation:owner",
            "rule:request-hash",
            "parent-a-child-a-message-a",
            "t2"
        )?,
        SettingAdmission::Existing
    );
    assert_eq!(
        restarted.put_setting_once(
            "automation:owner",
            "rule:request-hash",
            "parent-b-child-b-message-b",
            "t3"
        )?,
        SettingAdmission::Conflict
    );
    Ok(())
}

#[test]
fn companion_admission_preserves_legacy_rule_bytes_and_never_partially_commits() -> Result<()> {
    let mut writer = Writer::temporary()?;
    let scope = "automation:owner";
    let rule = r#"{"version":1,"value":"legacy"}"#;
    let key = "rule:one";
    let companion = "cwd-binding:one";
    assert_eq!(
        writer.put_setting_once_with_companion(
            scope, key, rule, "t1", Some((companion, "canonical")),
        )?,
        SettingAdmission::Stored,
    );
    assert_eq!(writer.get_setting(scope, key)?.as_deref(), Some(rule));
    assert_eq!(writer.get_setting(scope, companion)?.as_deref(), Some("canonical"));
    assert_eq!(
        writer.put_setting_once(scope, key, rule, "legacy-replay")?,
        SettingAdmission::Existing,
    );
    assert_eq!(
        writer.put_setting_once_with_companion(
            scope, key, rule, "t2", Some((companion, "different")),
        )?,
        SettingAdmission::Conflict,
    );
    assert_eq!(
        writer.put_setting_once_with_companion(
            scope, "rule:other", rule, "t3", Some((companion, "canonical")),
        )?,
        SettingAdmission::Conflict,
    );
    assert!(writer.get_setting(scope, "rule:other")?.is_none());
    assert_eq!(
        writer.put_setting_once(scope, "rule:legacy", rule, "t4")?,
        SettingAdmission::Stored,
    );
    assert_eq!(
        writer.put_setting_once_with_companion(
            scope, "rule:legacy", "changed", "t5", Some(("cwd-binding:legacy", "proof")),
        )?,
        SettingAdmission::Conflict,
    );
    assert!(writer.get_setting(scope, "cwd-binding:legacy")?.is_none());
    assert_eq!(
        writer.put_setting_once_with_companion(
            scope, "rule:legacy", rule, "t6", Some(("cwd-binding:legacy", "proof")),
        )?,
        SettingAdmission::Existing,
    );
    assert_eq!(writer.get_setting(scope, "rule:legacy")?.as_deref(), Some(rule));
    assert_eq!(writer.list_settings(scope, "rule:")?.len(), 2);
    Ok(())
}

#[test]
fn concurrent_duplicate_prepare_dispatches_once_and_unknown_is_not_replayed() -> Result<()> {
    use rusqlite::{Connection, functions::FunctionFlags};
    use std::sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    let path = std::env::temp_dir().join(format!(
        "herder-prepare-race-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    let _cleanup = Cleanup(path.clone());
    let open = || -> Result<Writer> {
        let connection = Connection::open(&path)?;
        connection.busy_timeout(Duration::from_secs(10))?;
        connection.pragma_update(None, "foreign_keys", true)?;
        connection.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(super::super::WRITER_VERSION),
        )?;
        Ok(Writer {
            connection: connection.into(),
        })
    };
    let mut observer = open()?;
    observer.connection.execute_batch(super::super::SCHEMA)?;
    const N: usize = 8;
    let start = Arc::new(Barrier::new(N));
    let prepared = Arc::new(Barrier::new(N));
    let submits = Arc::new(AtomicUsize::new(0));
    let workers: Vec<_> = (0..N)
        .map(|n| {
            let mut writer = open().unwrap();
            let start = Arc::clone(&start);
            let prepared = Arc::clone(&prepared);
            let submits = Arc::clone(&submits);
            std::thread::spawn(move || {
                let intent_id = format!("intent-{n}");
                let task_id = format!("task-{n}");
                start.wait();
                let result = writer.prepare_intent(&NewIntent {
                    intent_id: &intent_id,
                    task_id: &task_id,
                    principal: "p",
                    target: "target",
                    request_key: "key",
                    payload_hash: "hash",
                    now: "now",
                    retain_until: "later",
                });
                // All threads reach the barrier even on error, so failures do not hang the test.
                prepared.wait();
                let result = result.unwrap();
                let canonical_id = match &result {
                    PrepareResult::Created { intent_id, .. }
                    | PrepareResult::Existing { intent_id, .. } => intent_id,
                    PrepareResult::Conflict { .. } => panic!("identical payload conflicted"),
                };
                let claimed = writer.claim_dispatch(canonical_id, "dispatch").unwrap();
                if claimed {
                    submits.fetch_add(1, Ordering::SeqCst);
                }
                (result, claimed)
            })
        })
        .collect();
    let results: Vec<_> = workers.into_iter().map(|w| w.join().unwrap()).collect();
    assert_eq!(
        results
            .iter()
            .filter(|(r, _)| matches!(r, PrepareResult::Created { .. }))
            .count(),
        1
    );
    assert_eq!(results.iter().filter(|(_, claimed)| *claimed).count(), 1);
    assert_eq!(submits.load(Ordering::SeqCst), 1);
    let (canonical_intent, canonical_task) = match &results[0].0 {
        PrepareResult::Created { intent_id, task_id }
        | PrepareResult::Existing { intent_id, task_id } => (intent_id, task_id),
        _ => unreachable!(),
    };
    for (result, _) in &results {
        match result {
            PrepareResult::Created { intent_id, task_id }
            | PrepareResult::Existing { intent_id, task_id } => {
                assert_eq!((intent_id, task_id), (canonical_intent, canonical_task));
            }
            _ => panic!("unexpected conflict"),
        }
    }
    let conflict = observer.prepare_intent(&NewIntent {
        intent_id: "other",
        task_id: "other",
        principal: "p",
        target: "target",
        request_key: "key",
        payload_hash: "different",
        now: "now",
        retain_until: "later",
    })?;
    assert_eq!(
        conflict,
        PrepareResult::Conflict {
            intent_id: canonical_intent.clone(),
            task_id: canonical_task.clone()
        }
    );
    let counts: (i64, i64) = observer.connection.query_row(
        "SELECT (SELECT count(*) FROM intents), (SELECT count(*) FROM tasks)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(counts, (1, 1));
    observer.connection.execute(
        "UPDATE intents SET state = 'unknown' WHERE intent_id = ?1",
        [canonical_intent],
    )?;
    let retry = observer.prepare_intent(&NewIntent {
        intent_id: "retry",
        task_id: "retry",
        principal: "p",
        target: "target",
        request_key: "key",
        payload_hash: "hash",
        now: "later",
        retain_until: "later",
    })?;
    assert_eq!(
        retry,
        PrepareResult::Existing {
            intent_id: canonical_intent.clone(),
            task_id: canonical_task.clone()
        }
    );
    if observer.claim_dispatch(canonical_intent, "retry")? {
        submits.fetch_add(1, Ordering::SeqCst);
    }
    assert_eq!(submits.load(Ordering::SeqCst), 1);
    Ok(())
}

#[test]
fn dispatch_claim_has_one_winner_and_unknown_is_never_claimed() -> Result<()> {
    use rusqlite::{Connection, functions::FunctionFlags};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    let path = std::env::temp_dir().join(format!(
        "herder-cas-{}-{}.sqlite",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let open = || -> Result<Writer> {
        let connection = Connection::open(&path)?;
        connection.busy_timeout(Duration::from_secs(10))?;
        connection.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(1),
        )?;
        Ok(Writer {
            connection: connection.into(),
        })
    };
    let mut writer = open()?;
    writer.connection.execute_batch(super::super::SCHEMA)?;
    writer.prepare_intent(&NewIntent {
        intent_id: "i",
        task_id: "t",
        principal: "p",
        target: "target",
        request_key: "key",
        payload_hash: "hash",
        now: "created",
        retain_until: "later",
    })?;
    let barrier = Arc::new(Barrier::new(8));
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let writer = open().unwrap();
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                writer.claim_dispatch("i", "claimed").unwrap()
            })
        })
        .collect();
    let winners = workers
        .into_iter()
        .map(|worker| worker.join().unwrap())
        .filter(|won| *won)
        .count();
    assert_eq!(winners, 1);
    assert!(!writer.claim_dispatch("i", "again")?);
    assert!(!writer.claim_dispatch("missing", "again")?);
    let (state, updated): (String, String) = writer.connection.query_row(
        "SELECT state, updated_at FROM intents WHERE intent_id = 'i'",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!(
        (state.as_str(), updated.as_str()),
        ("dispatching", "claimed")
    );
    writer.connection.execute(
        "UPDATE intents SET state = 'unknown' WHERE intent_id = 'i'",
        [],
    )?;
    assert!(!writer.claim_dispatch("i", "retry")?);
    let state: String = writer.connection.query_row(
        "SELECT state FROM intents WHERE intent_id = 'i'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(state, "unknown");
    drop(writer);
    std::fs::remove_file(path).unwrap();
    Ok(())
}

#[test]
fn key_matches_payload_and_conflicts_without_creating_extra_tasks() -> Result<()> {
    let mut writer = Writer::temporary()?;
    let mut request = NewIntent {
        intent_id: "i1",
        task_id: "t1",
        principal: "p",
        target: "target",
        request_key: "key",
        payload_hash: "hash1",
        now: "now",
        retain_until: "later",
    };
    assert_eq!(
        writer.prepare_intent(&request)?,
        PrepareResult::Created {
            intent_id: "i1".into(),
            task_id: "t1".into()
        }
    );
    request.intent_id = "i2";
    request.task_id = "t2";
    assert_eq!(
        writer.prepare_intent(&request)?,
        PrepareResult::Existing {
            intent_id: "i1".into(),
            task_id: "t1".into()
        }
    );
    request.payload_hash = "hash2";
    assert_eq!(
        writer.prepare_intent(&request)?,
        PrepareResult::Conflict {
            intent_id: "i1".into(),
            task_id: "t1".into()
        }
    );
    let (tasks, intents): (i64, i64) = writer.connection.query_row(
        "SELECT (SELECT count(*) FROM tasks), (SELECT count(*) FROM intents)",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    assert_eq!((tasks, intents), (1, 1));
    request.target = "other";
    assert!(matches!(
        writer.prepare_intent(&request)?,
        PrepareResult::Created { .. }
    ));
    Ok(())
}

#[test]
fn insert_failure_rolls_back_task() -> Result<()> {
    let mut writer = Writer::temporary()?;
    let mut request = NewIntent {
        intent_id: "i",
        task_id: "t1",
        principal: "p",
        target: "a",
        request_key: "k",
        payload_hash: "h",
        now: "now",
        retain_until: "later",
    };
    writer.prepare_intent(&request)?;
    request.task_id = "t2";
    request.target = "b";
    assert!(writer.prepare_intent(&request).is_err());
    let count: i64 = writer.connection.query_row(
        "SELECT count(*) FROM tasks WHERE task_id = 't2'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(count, 0);
    Ok(())
}
