//! Durable exact-session cadence state and its side-effect-free decision core.
//!
//! The native owner is the only poller when `AGENT_HERDER_CADENCE_OWNER=rust`.
//! Delivery is intentionally supplied by the existing scoped-stop owner in the
//! next integration layer, after the store has durably claimed the input key.
use chrono::{DateTime, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

pub const CADENCE_MESSAGE: &str = "Продолжи исходную задачу в этом же чате: проверь актуальное состояние, выполни следующий полезный шаг и обнови результат. Если цель достигнута, заверши cadence через cadence_control action=complete. При явной паузе прекрати расписание через action=pause. Это пробуждение не разрешает финансовые или иные ранее не разрешённые внешние действия.";

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub enum State {
    #[serde(rename = "scheduled")]
    Scheduled,
    #[serde(rename = "dispatching")]
    Dispatching,
    #[serde(rename = "delivery_unknown")]
    DeliveryUnknown,
    #[serde(rename = "blocked")]
    Blocked,
    #[serde(rename = "paused")]
    Paused,
    #[serde(rename = "complete")]
    Complete,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Observation {
    Idle,
    Busy,
    Held,
    Waiting,
    Unavailable,
    Unknown,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub id: String,
    pub session_id: String,
    pub request_id: String,
    pub message: String,
    pub harness: String,
    pub activated_at: String,
    pub next_at: String,
    pub state: State,
    pub sequence: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_wake_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(flatten)]
    pub unknown: Map<String, Value>,
}

pub fn next_at(activation_ms: i64, after_ms: i64) -> i64 {
    const M: i64 = 60_000;
    if after_ms < activation_ms + 60 * M {
        return (after_ms + 15 * M).min(activation_ms + 60 * M);
    }
    if after_ms < activation_ms + 120 * M {
        return (after_ms + 30 * M).min(activation_ms + 120 * M);
    }
    let dt = DateTime::<Utc>::from_timestamp_millis(after_ms).expect("valid timestamp");
    let mut hour = dt
        .with_minute(45)
        .unwrap()
        .with_second(0)
        .unwrap()
        .with_nanosecond(0)
        .unwrap();
    if hour.timestamp_millis() <= after_ms {
        hour += chrono::Duration::hours(1);
    }
    hour.timestamp_millis()
}

pub fn id_for(session_id: &str, request_id: &str) -> String {
    let mut h = Sha256::new();
    h.update(serde_json::to_vec(&(session_id, request_id)).expect("tuple serializes"));
    let digest = h.finalize();
    let encoded = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    format!("cadence_{}", &encoded[..32])
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Wait,
    Pause(&'static str),
    Skip(&'static str),
    Claim,
}

pub fn plan(row: &Row, observation: Observation, now_ms: i64) -> Step {
    if row.state != State::Scheduled {
        return Step::Wait;
    }
    if observation == Observation::Held {
        return Step::Pause("HumanStop");
    }
    if observation == Observation::Waiting || observation == Observation::Unknown {
        return Step::Wait;
    }
    let due = parse(&row.next_at);
    let activation = parse(&row.activated_at);
    let hourly = due > activation + 120 * 60_000;
    if due <= now_ms && hourly && (observation == Observation::Busy || now_ms - due >= 60_000) {
        return Step::Skip(if observation == Observation::Busy {
            "busy hourly slot skipped"
        } else {
            "expired hourly slot skipped"
        });
    }
    if observation == Observation::Idle && due <= now_ms {
        Step::Claim
    } else {
        Step::Wait
    }
}

fn parse(value: &str) -> i64 {
    DateTime::parse_from_rfc3339(value)
        .expect("cadence timestamp")
        .timestamp_millis()
}

pub struct Store {
    path: PathBuf,
}
impl Store {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
    pub fn load(&self) -> io::Result<Vec<Row>> {
        match fs::read_to_string(&self.path) {
            Ok(s) => serde_json::from_str(&s).map_err(io::Error::other),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(vec![]),
            Err(e) => Err(e),
        }
    }
    pub fn save(&self, rows: &[Row]) -> io::Result<()> {
        let parent = self.path.parent().unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let tmp = self
            .path
            .with_extension(format!("tmp-{}", std::process::id()));
        let bytes = serde_json::to_vec_pretty(rows).map_err(io::Error::other)?;
        {
            use std::{io::Write, os::unix::fs::OpenOptionsExt};
            let mut f = fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp)?;
            f.write_all(&bytes)?;
            f.write_all(b"\n")?;
            f.sync_all()?;
        }
        fs::rename(&tmp, &self.path)?;
        fs::File::open(parent)?.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    fn row(next: i64) -> Row {
        Row {
            id: "cadence_x".into(),
            session_id: "s".into(),
            request_id: "r".into(),
            message: "m".into(),
            harness: "codex".into(),
            activated_at: DateTime::<Utc>::from_timestamp_millis(0)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            next_at: DateTime::<Utc>::from_timestamp_millis(next)
                .unwrap()
                .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
            state: State::Scheduled,
            sequence: 0,
            last_wake_at: None,
            input_id: None,
            result: None,
            reason: None,
            unknown: Map::new(),
        }
    }
    #[test]
    fn cadence_steps_match_ts() {
        let got = (0..9).fold(vec![], |mut v, _| {
            let a = next_at(0, *v.last().unwrap_or(&0));
            v.push(a);
            v
        });
        assert_eq!(
            got,
            [
                900000, 1800000, 2700000, 3600000, 5400000, 7200000, 9900000, 13500000, 17100000
            ]
        );
    }
    #[test]
    fn planner_covers_terminal_and_unknown_states() {
        let r = row(900000);
        assert_eq!(plan(&r, Observation::Held, 0), Step::Pause("HumanStop"));
        assert_eq!(plan(&r, Observation::Unknown, 900000), Step::Wait);
        let mut d = r.clone();
        d.state = State::Dispatching;
        assert_eq!(plan(&d, Observation::Idle, 9_999_999), Step::Wait);
    }
    #[test]
    fn busy_and_expired_hourly_slots_skip() {
        let r = row(9_480_000);
        assert_eq!(
            plan(&r, Observation::Busy, 9_480_000),
            Step::Skip("busy hourly slot skipped")
        );
        assert_eq!(
            plan(&r, Observation::Idle, 9_540_000),
            Step::Skip("expired hourly slot skipped")
        );
    }
    #[test]
    fn ts_json_round_trips_unknown_fields() {
        let d = tempdir().unwrap();
        let p = d.path().join("cadence.json");
        let s = Store::new(&p);
        let mut r = row(900000);
        r.unknown
            .insert("futureField".into(), Value::String("kept".into()));
        s.save(&[r.clone()]).unwrap();
        let got = s.load().unwrap();
        assert_eq!(
            got[0].unknown.get("futureField"),
            r.unknown.get("futureField")
        );
    }
}
