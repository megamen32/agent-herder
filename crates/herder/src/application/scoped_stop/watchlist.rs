//! Owner-private watchlist state. One guarded settings row is a complete named list.
use super::ScopedAuthority;
use crate::{
    auth::identity::{Caller, ConnectionIdentity},
    mcp::catalog::{DeliveryPeer, Watch},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub const PIN_LIMIT: usize = 12;
pub const STATUS_BYTES: usize = 16384;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Pin {
    pub target: DeliveryPeer,
    pub goal: String,
    pub note: String,
    pub pinned_at: i64,
    pub last_reported_at: Option<i64>,
}
fn valid_target(t: &DeliveryPeer) -> bool {
    let parts = [&t.host_id, &t.harness, &t.native_session_id];
    parts
        .iter()
        .all(|s| !s.trim().is_empty() && !s.chars().any(char::is_control))
        && parts.iter().map(|s| s.len()).sum::<usize>() <= 192
}
pub fn list_name(action: &Watch) -> Result<&str, &'static str> {
    let name = match action {
        Watch::Pin { list, .. }
        | Watch::Unpin { list, .. }
        | Watch::List { list }
        | Watch::Status { list, .. }
        | Watch::MarkReported { list, .. } => list,
    };
    let name = name.as_deref().unwrap_or("default");
    if name.trim().is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
        return Err("invalid_list");
    }
    Ok(name)
}
impl ScopedAuthority {
    pub fn watch_pins(
        &self,
        identity: &ConnectionIdentity,
        action: &Watch,
        resolved: Option<DeliveryPeer>,
        now: i64,
    ) -> Result<Vec<Pin>, &'static str> {
        let Caller::Principal(principal) = identity.caller() else {
            return Err("unauthorized");
        };
        let scope = json!(["watchlist", principal.id.0]).to_string();
        let list = list_name(action)?;
        let (_gate, writer) = self.lock().map_err(|_| "watch_store_unavailable")?;
        let db = writer.connection();
        let old: Option<String> = db
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                params![scope, list],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| "watch_store_unavailable")?;
        let mut pins: Vec<Pin> = serde_json::from_str(old.as_deref().unwrap_or("[]"))
            .map_err(|_| "invalid_watch_store")?;
        match action {
            Watch::List { .. } | Watch::Status { .. } => return Ok(pins),
            Watch::Pin { goal, note, .. } => {
                let target = resolved.ok_or("invalid_target")?;
                if !valid_target(&target)
                    || goal.trim().is_empty()
                    || goal.len() > 512
                    || note.as_ref().is_some_and(|n| n.len() > 4096)
                {
                    return Err("invalid_pin");
                }
                let note = note.clone().unwrap_or_default();
                if let Some(pin) = pins.iter_mut().find(|p| p.target == target) {
                    pin.goal = goal.clone();
                    pin.note = note
                } else {
                    if pins.len() >= PIN_LIMIT {
                        return Err("watchlist_full");
                    }
                    pins.push(Pin {
                        target,
                        goal: goal.clone(),
                        note,
                        pinned_at: now,
                        last_reported_at: None,
                    });
                }
            }
            Watch::Unpin { target, .. } => pins.retain(|p| &p.target != target),
            Watch::MarkReported { targets, .. } => {
                if targets
                    .as_ref()
                    .is_some_and(|ts| ts.iter().any(|t| !pins.iter().any(|p| &p.target == t)))
                {
                    return Err("unknown_pin");
                }
                for pin in &mut pins {
                    if targets.as_ref().is_none_or(|ts| ts.contains(&pin.target)) {
                        pin.last_reported_at = Some(now)
                    }
                }
            }
        }
        let data = serde_json::to_string(&pins).map_err(|_| "invalid_watch_store")?;
        if old.as_deref() != Some(&data) {
            let update = if pins.is_empty() {
                db.execute(
                    "DELETE FROM settings WHERE scope=?1 AND setting_key=?2",
                    params![scope, list],
                )
            } else {
                db.execute(
                    "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
                     VALUES(?1,?2,?3,1,?4) ON CONFLICT(scope,setting_key) DO UPDATE SET
                     value_json=excluded.value_json, revision=settings.revision+1, updated_at=excluded.updated_at",
                    params![scope, list, data, now.to_string()],
                )
            };
            update.map_err(|_| "watch_store_unavailable")?;
        }
        Ok(pins)
    }
}
/// Limit JSON-escaped bytes as quotes, control characters and Unicode differ in cost.
pub fn excerpt(text: &str, budget: usize) -> String {
    let mut size = 0;
    let mut end = 0;
    for (i, c) in text.char_indices() {
        size += match c {
            '"' | '\\' | '\n' | '\r' | '\t' | '\u{8}' | '\u{c}' => 2,
            c if c < ' ' => 6,
            c => c.len_utf8(),
        };
        if size <= budget.saturating_sub(3) {
            end = i + c.len_utf8()
        }
        if size > budget {
            return format!("{}…", &text[..end]);
        }
    }
    text.into()
}
pub fn classify(runtime: &str, event: Option<&str>) -> &'static str {
    match runtime {
        "owner_unreachable" => "owner_unreachable",
        "active" | "running" | "busy" => "running",
        "failed" | "systemError" => "failed",
        "stopped" | "archived" => "stopped",
        "completed" => "completed",
        "needs_input" | "waiting" => "idle",
        _ => match event {
            Some("failed") => "failed",
            Some("stopped") => "stopped",
            Some("completed") => "completed",
            Some("running") if runtime != "idle" => "running",
            _ if runtime == "idle" => "idle",
            _ => "unknown",
        },
    }
}
pub fn observation_result(observation: Result<Value, String>) -> Value {
    observation.unwrap_or_else(|code| {
        let state = match code.as_str() {
            "owner_unreachable" | "owner_adapter_unavailable" | "owner_read_unavailable" => {
                "owner_unreachable"
            }
            _ => "unknown",
        };
        json!({"status": state})
    })
}

pub fn report(list: &str, observations: Vec<(Pin, Value)>, minutes: u32, now: i64) -> Value {
    let mut counts = BTreeMap::new();
    let mut rows = Vec::with_capacity(observations.len());
    for (pin, snapshot) in observations {
        let state = classify(
            snapshot["status"].as_str().unwrap_or("unknown"),
            snapshot["event"].as_str(),
        );
        let activity = snapshot["lastActivityAt"].as_i64();
        let age = activity.map(|ts| now.saturating_sub(ts).max(0) / 1000);
        let stalled = state == "running" && age.is_some_and(|a| a >= i64::from(minutes) * 60);
        let terminal = matches!(state, "completed" | "failed" | "stopped");
        let finished = terminal
            && pin.last_reported_at.is_none_or(|reported| {
                snapshot["finishedAt"]
                    .as_i64()
                    .is_some_and(|t| t > reported)
            });
        *counts.entry(state).or_insert(0usize) += 1;
        let row = json!({
            "target": pin.target, "goal": excerpt(&pin.goal, 96), "note": excerpt(&pin.note, 96),
            "state": state, "lastActivityAt": activity, "ageSeconds": age,
            "stalled": stalled, "finishedUnreported": finished,
            "lastResult": {
                "assistant": snapshot["assistant"].as_str().map(|s| excerpt(s, 160)),
                "task_complete": state == "completed",
                "counts": {
                    "messages": snapshot["counts"]["messages"].as_u64(),
                    "toolCalls": snapshot["counts"]["toolCalls"].as_u64(),
                    "errors": snapshot["counts"]["errors"].as_u64()
                }
            }
        });
        rows.push((stalled || finished || state == "failed", row));
    }
    rows.sort_by_key(|(attention, _)| !*attention);
    let attention: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.0)
        .map(|(i, _)| i)
        .collect();
    let summary = format!(
        "{} pinned; {} need attention. {}",
        rows.len(),
        attention.len(),
        counts
            .iter()
            .map(|(k, v)| format!("{k} {v}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let result = json!({"list":list,"summary":summary,"counts":counts,"attention":attention,"pins":rows.into_iter().map(|(_,v)|v).collect::<Vec<_>>()});
    debug_assert!(result.to_string().len() <= STATUS_BYTES);
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    fn pin(i: usize) -> Pin {
        Pin {
            target: DeliveryPeer {
                host_id: "h".into(),
                harness: "codex".into(),
                native_session_id: i.to_string(),
            },
            goal: "goal".into(),
            note: "note".into(),
            last_reported_at: Some(500),
            pinned_at: 100,
        }
    }
    #[test]
    fn classify_latest_turn() {
        for (runtime, event, want) in [
            ("idle", None, "idle"),
            ("idle", Some("completed"), "completed"),
            ("running", Some("completed"), "running"),
            ("stopped", Some("completed"), "stopped"),
            ("unknown", Some("failed"), "failed"),
            ("unknown", None, "unknown"),
        ] {
            assert_eq!(classify(runtime, event), want)
        }
    }
    #[test]
    fn stall_reporting_and_attention_order() {
        let values = [
            json!({"status":"idle","event":"completed","finishedAt":500,"lastActivityAt":999}),
            json!({"status":"running","lastActivityAt":0}),
            json!({"status":"failed","finishedAt":501}),
        ];
        let rows = values
            .into_iter()
            .enumerate()
            .map(|(i, v)| (pin(i), v))
            .collect();
        let r = report("default", rows, 30, 1_800_000);
        assert_eq!(r["attention"], json!([0, 1]));
        assert_eq!(r["pins"][0]["stalled"], true);
        assert_eq!(r["pins"][1]["finishedUnreported"], true);
        assert_eq!(r["pins"][2]["finishedUnreported"], false);
        assert_eq!(
            report(
                "x",
                vec![(pin(0), json!({"status":"running","lastActivityAt":1}))],
                30,
                1_800_000
            )["pins"][0]["stalled"],
            false
        );
    }
    #[test]
    fn whole_list_budget_includes_escaped_notes_and_attention() {
        let text = "\u{1}\"\\🌱".repeat(100);
        let rows = (0..PIN_LIMIT)
            .map(|i| {
                let mut p = pin(i);
                p.target.native_session_id = "\\".repeat(180);
                p.goal = text.clone();
                p.note = text.clone();
                (p, json!({"status":"failed","assistant":text}))
            })
            .collect();
        let r = report("default", rows, 30, 1000);
        assert_eq!(r["pins"].as_array().unwrap().len(), PIN_LIMIT);
        assert!(r.to_string().len() <= STATUS_BYTES);
        assert!(r["pins"][0]["note"].as_str().unwrap().ends_with('…'));
    }
}
