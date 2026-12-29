use super::*;
use crate::application::coordination::{channel::key_hash, channel_store::ChannelStore};
use std::io;
#[cfg(unix)]
use std::{
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
};

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Arm {
    Old,
    Fresh,
    Control,
}

pub fn decide(
    action: &Action,
    cfg: &Value,
    member: &str,
    count: u64,
    topic: &str,
    seq: u64,
) -> Arm {
    let share = cfg["share"].as_u64().unwrap_or_default();
    let allowed = cfg["members"] == "*"
        || cfg["members"]
            .as_array()
            .is_some_and(|names| names.iter().any(|n| n == member));
    let cap = cfg
        .get("per_day")
        .map_or(Some(10), Value::as_u64)
        .unwrap_or_default();
    if *action != HandOver || !(1..=100).contains(&share) || !allowed || count >= cap {
        return Arm::Old;
    }
    let hash = key_hash(&format!("{topic}:{seq}"));
    if u64::from_str_radix(&hash[..16], 16).unwrap() % 100 < share {
        Arm::Fresh
    } else {
        Arm::Control
    }
}

pub fn estimate(section: &Value, row: &Value, now: i64) -> Estimate {
    let model = row["model"].as_str().unwrap_or_default();
    let idle = activity_ms(&row["lastActivityAt"])
        .and_then(|at| i64::try_from(at).ok())
        .filter(|at| *at <= now && mailbox_cold::is_quiet(row))
        .map(|at| now - at);
    let cut = row["meta"]["cut"].as_str().unwrap_or_default();
    choice(
        row["meta"]["contextTokens"].as_u64(),
        idle.filter(|_| !cut.trim().is_empty()),
        mailbox_cold::parse(section).0.after_ms(model),
        cut.chars().count(),
        prices(section, model),
        base(section),
    )
}

#[cfg(unix)]
fn expired(path: &std::path::Path) -> bool {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age.as_secs() >= 7 * 86400)
}

#[cfg(unix)]
pub fn recent(path: &std::path::Path) -> Option<Vec<u8>> {
    if expired(path) {
        return None;
    }
    fs::read(path).ok()
}

// The private transcript observation store relies on Unix file modes.
#[cfg(not(unix))]
pub fn recent(_path: &std::path::Path) -> Option<Vec<u8>> {
    None
}

#[cfg(unix)]
fn allowed(store: &ChannelStore, members: &Value, session: &str) -> io::Result<bool> {
    use crate::application::coordination::mailbox_session::canonical;
    if members != "*" && !members.is_array() {
        return Ok(false);
    }
    for topic in store.topics()? {
        let Some(path) = store.topic_path(&topic) else {
            continue;
        };
        if store.read(&path)?.members.iter().any(|(name, member)| {
            (members == "*"
                || members
                    .as_array()
                    .is_some_and(|names| names.iter().any(|n| n == name)))
                && member
                    .session
                    .as_deref()
                    .is_some_and(|s| canonical(s) == session)
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Only opted-in mailbox members may leave transcript text on disk.
pub fn remember(store: &ChannelStore, cfg: &Value, session: &str, row: &Value) -> io::Result<()> {
    write_observation(store, cfg, session, row, std::time::SystemTime::now())
}

#[cfg(unix)]
pub fn write_observation(
    store: &ChannelStore,
    cfg: &Value,
    session: &str,
    row: &Value,
    observed: std::time::SystemTime,
) -> io::Result<()> {
    if !matches!(cfg["share"].as_u64(), Some(1..=100)) || !allowed(store, &cfg["members"], session)?
    {
        return Ok(());
    }
    let dir = store.root().join(".observations");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    for entry in fs::read_dir(&dir)? {
        let path = entry?.path();
        if expired(&path) {
            let _ = fs::remove_file(path);
        }
    }
    let path = dir.join(key_hash(session));
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)?;
    file.write_all(row.to_string().as_bytes())?;
    file.set_modified(observed)?;
    fs::rename(temp, path)
}

#[cfg(not(unix))]
pub fn write_observation(
    _store: &ChannelStore,
    _cfg: &Value,
    _session: &str,
    _row: &Value,
    _observed: std::time::SystemTime,
) -> io::Result<()> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "private observation store requires proven file permissions"))
}

#[cfg(all(test, not(unix)))]
#[test]
fn private_observations_refuse_unproven_file_permissions() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("existing");
    std::fs::write(&path, b"fixture").unwrap();
    assert!(recent(&path).is_none());
    let store = ChannelStore::new(dir.path().join("mail"));
    let err = remember(&store, &Value::Null, "fixture", &Value::Null).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    assert!(!store.root().join(".observations").exists());
}

#[test]
fn eligibility_and_stable_cohorts() {
    use serde_json::json;
    let now = 1800000000000_i64;
    let cold = json!({"model":"opus-5-6","status":"idle","lastActivityAt":now-7200000,
        "meta":{"cut":"brief","contextTokens":300000}});
    for (field, value) in [
        ("status", json!("running")),
        ("lastActivityAt", json!(now)),
        ("lastActivityAt", Value::Null),
        ("meta", Value::Null),
    ] {
        let mut row = cold.clone();
        row[field] = value;
        assert_eq!(estimate(&Value::Null, &row, now).action, Wake);
    }
    let action = estimate(&Value::Null, &cold, now).action;
    for (share, count, name, expected) in [
        (0, 0, "a", Arm::Old),
        (100, 0, "a", Arm::Fresh),
        (100, 10, "a", Arm::Old),
        (100, 0, "b", Arm::Old),
    ] {
        assert_eq!(
            decide(
                &action,
                &json!({"share":share,"members":["a"]}),
                name,
                count,
                "t",
                1
            ),
            expected
        );
    }
    let arm = |seq| {
        decide(
            &action,
            &json!({"share":50,"members":"*"}),
            "a",
            0,
            "t",
            seq,
        )
    };
    for seq in 1..100 {
        assert_eq!(arm(seq), arm(seq));
    }
    assert!((1..100).any(|seq| arm(seq) == Arm::Control));
}
