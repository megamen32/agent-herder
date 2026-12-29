use super::*;
use crate::application::coordination::{channel::key_hash, channel_store::ChannelStore};
use std::{
    fs, io,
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
    )
}

/// The web adapter and mail worker share the private channel root. Never expose
/// transcript text through session_status or the topic log.
pub fn remember(store: &ChannelStore, session: &str, row: &Value) -> io::Result<()> {
    let dir = store.root().join(".observations");
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let path = dir.join(key_hash(session));
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)?;
    file.write_all(row.to_string().as_bytes())?;
    fs::rename(temp, path)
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
