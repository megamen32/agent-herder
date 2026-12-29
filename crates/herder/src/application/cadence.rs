//! One-time handoff from the retired scheduler. No delivery loop.
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::io;
#[cfg(unix)]
mod store;
#[cfg(unix)]
pub use store::Store;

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
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub id: String,
    pub session_id: String,
    pub request_id: String,
    pub message: String,
    #[serde(default = "default_harness")]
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
    after_ms + 60 * M - (after_ms - 45 * M).rem_euclid(60 * M)
}

fn parse(value: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.timestamp_millis())
}

fn default_harness() -> String {
    "codex".into()
}

const RECIPE: &str = include_str!("../../workflows/cadence.json");

fn migrate(row: &Row, now: i64, busy: bool) -> io::Result<Value> {
    if row.state == State::Complete {
        return Ok(Value::Null);
    }
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "invalid legacy schedule");
    let start = parse(&row.activated_at).ok_or_else(invalid)?;
    let mut due = parse(&row.next_at).ok_or_else(invalid)?;
    if start < 0
        || due < start
        || row.sequence >= (1 << 53) - 1
        || row.id.is_empty()
        || row.session_id.is_empty()
    {
        return Err(invalid());
    }
    if due > start + 7_200_000 && due <= now && (busy || now - due >= 60_000) {
        due = next_at(start, now);
    }
    let message = if row
        .message
        .starts_with("Продолжи исходную задачу в этом же чате:")
        && row.message.contains("заверши cadence через")
    {
        format!(
            "Продолжи исходную задачу в этом же чате. При завершении или явной паузе останови рецепт cadence (ключ {}). Пробуждение не разрешает новых внешних действий.",
            row.id
        )
    } else {
        row.message.clone()
    };
    Ok(
        json!({"start":start,"due":due,"sequence":row.sequence,"message":message,
        "owner":{"harness":row.harness,"native_session_id":row.session_id},
        "paused":row.state!=State::Scheduled,"legacyState":row.state,"inputId":row.input_id,
        "reason":row.reason,"requestId":row.request_id}),
    )
}

/// Freeze the old writer and its original import payload in one fenced commit.
/// A lost response must replay exactly the same request keys AND values.
#[cfg(unix)]
pub fn prepare(store: &Store, now: i64, target: &str) -> io::Result<Vec<Value>> {
    let recipe: Value = serde_json::from_str(RECIPE)?;
    let name = &recipe["name"];
    store.update(|rows| {
        let mut calls = vec![json!({"name":"workflow_save","arguments":recipe})];
        for r in rows {
            if r.state == State::Complete {
                continue;
            }
            let key = &r.id;
            let value = if let Some(saved) = r.unknown.get("workflowImport") {
                if r.state != State::Paused || saved["target"] != target {
                    return Err(io::Error::other("legacy owner or import target changed"));
                }
                saved.clone()
            } else {
                let mut value = migrate(r, now, false)?;
                value["target"] = json!(target);
                r.unknown.insert("workflowImport".into(), value.clone());
                r.state = State::Paused;
                value
            };
            calls.push(json!({"name":"workflow_state_set","arguments":{
                "name":name,"key":key,"value":value,"revision":0,"request_key":format!("import:{key}")
            }}));
            if value["paused"] == false {
                calls.push(json!({"name":"workflow_run","arguments":{
                    "name":name,"args":{"key":key},"request_key":format!("start:{key}")
                }}));
            }
        }
        Ok(calls)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use tempfile::tempdir;
    #[test]
    fn migration() {
        let mut r = row(9_900_000);
        assert_eq!(migrate(&r, 9_959_999, false).unwrap()["due"], 9_900_000);
        for (now, busy) in [(9_900_000, true), (9_960_000, false)] {
            assert_eq!(migrate(&r, now, busy).unwrap()["due"], 13_500_000);
        }
        for state in [
            State::Paused,
            State::Blocked,
            State::Dispatching,
            State::DeliveryUnknown,
        ] {
            r.state = state;
            assert_eq!(migrate(&r, 0, false).unwrap()["paused"], true);
        }
        r.state = State::Complete;
        assert!(migrate(&r, 0, false).unwrap().is_null());
    }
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
    #[cfg(unix)]
    #[test]
    fn fenced_import_replays_only_the_original_calls() {
        let d = tempdir().unwrap();
        let store = Store::new(d.path().join("cadence.json"));
        let active = row(9_900_000);
        let mut paused = active.clone();
        paused.id = "paused".into();
        paused.state = State::DeliveryUnknown;
        store
            .update(|rows| {
                rows.extend([active, paused]);
                Ok(())
            })
            .unwrap();
        let calls = prepare(&store, 0, "local").unwrap();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls, prepare(&store, 10_000_000, "local").unwrap());
        assert!(prepare(&store, 0, "other").is_err());
        assert!(
            store
                .load()
                .unwrap()
                .iter()
                .all(|r| r.state == State::Paused)
        );
        for call in &calls {
            crate::mcp::catalog::dispatch(
                call["name"].as_str().unwrap(),
                call["arguments"].clone(),
            )
            .unwrap();
        }
        let source =
            crate::workflows::compile_workflow(calls[0]["arguments"]["source"].as_str().unwrap())
                .unwrap();
        replay(&source, &calls[1]["arguments"]["value"], "confirmed");
        replay(&source, &calls[1]["arguments"]["value"], "delivery_unknown");
    }

    fn replay(source: &str, initial: &Value, status: &str) {
        use crate::workflows::{Journal, JournalValue, StepResult, run_step};
        let mut journal = Journal::new();
        let args = json!({"key":"cadence_x"});
        let mut current = initial.clone();
        let mut revision = 1;
        let mut effects = vec![];
        for _ in 0..16 {
            let c = match run_step(source, &journal, &args) {
                StepResult::Suspended(mut calls) => calls.remove(0),
                StepResult::Completed(_) => break,
                other => panic!("{other:?}"),
            };
            let a = &c.args;
            let value = match c.kind.as_str() {
                "state.list" => json!([{"key":"cadence_x","value":initial,"revision":1}]),
                "state.set" => {
                    assert_eq!(a["expectedRevision"], revision);
                    revision += 1;
                    current = a["value"].clone();
                    json!({"revision":revision})
                }
                "now" => json!(9_900_000),
                "sleep" => Value::Null,
                "herder" | "mcp" => {
                    let tool = a["tool"].as_str().unwrap();
                    crate::mcp::catalog::dispatch(tool, a["args"].clone()).unwrap();
                    if c.kind == "mcp" {
                        effects.push(tool.to_owned());
                    }
                    match tool {
                        "session_resolve" => json!({"session_ref":"session:s"}),
                        "wait_register" | "automation_get" => {
                            if tool == "wait_register" {
                                assert_eq!(
                                    a["args"]["kind"],
                                    json!({"kind":"slot","at_ms":9900000,"grace_ms":60000})
                                );
                            }
                            json!({"rule_ref":"wait-rule:r","request_key":"cadence_x:1:9900000","session_ref":"session:s","status":status})
                        }
                        "workflow_run" => json!({"run_id":"next"}),
                        _ => panic!("{tool}"),
                    }
                }
                _ => panic!("{c:?}"),
            };
            journal.insert(
                c.key,
                JournalValue::Ok {
                    ok: true,
                    value,
                    rev: 0,
                    issued_rev: 0,
                },
            );
        }
        if status == "confirmed" {
            assert_eq!(effects, ["wait_register", "workflow_run"]);
            assert_eq!(current["due"], 13_500_000);
            assert_eq!(current["sequence"], 1);
        } else {
            assert_eq!(effects, ["wait_register"]);
            assert_eq!(current["paused"], true);
            assert_eq!(current["reason"], status);
        }
    }
    #[cfg(unix)]
    #[test]
    fn ts_json_round_trips_unknown_fields() {
        let d = tempdir().unwrap();
        let p = d.path().join("cadence.json");
        let s = Store::new(&p);
        let mut r = row(900000);
        r.unknown
            .insert("futureField".into(), Value::String("kept".into()));
        s.update(|rows| {
            rows.push(r.clone());
            Ok(())
        })
        .unwrap();
        let got = s.load().unwrap();
        assert_eq!(
            got[0].unknown.get("futureField"),
            r.unknown.get("futureField")
        );
    }
}
