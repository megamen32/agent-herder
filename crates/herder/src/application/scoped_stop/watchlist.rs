//! Owner-private watchlist state. One guarded settings row is a complete named list.
use super::ScopedAuthority;
use super::attribution::{OwnedAttribution, Scope, selected};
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

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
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
        | Watch::List { list, .. }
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
        implicit: &[DeliveryPeer],
    ) -> Result<Vec<Pin>, &'static str> {
        let Caller::Principal(principal) = identity.caller() else {
            return Err("unauthorized");
        };
        let scope = json!(["watchlist", principal.id.0]).to_string();
        let list = list_name(action)?;
        let (_gate, writer) = self
            .lock_bounded(std::time::Duration::from_millis(150))
            .map_err(|_| "watch_store_unavailable")?;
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
        // Acknowledgment belongs to the named list. Implicit children do not
        // consume manual pin capacity or become permanent pins when reported.
        let marks_scope = json!(["watch-reports", principal.id.0, list]).to_string();
        let merge_children = |mut pins: Vec<Pin>| -> Result<Vec<Pin>, &'static str> {
            for target in implicit {
                if pins.iter().any(|p| &p.target == target) {
                    continue;
                }
                let key = serde_json::to_string(target).map_err(|_| "invalid_target")?;
                let marked = db.query_row(
                    "SELECT CAST(value_json AS INTEGER) FROM settings WHERE scope=?1 AND setting_key=?2",
                    params![marks_scope,key], |r| r.get(0),
                ).optional().map_err(|_| "watch_store_unavailable")?;
                pins.push(Pin {
                    target: target.clone(),
                    goal: String::new(),
                    note: String::new(),
                    pinned_at: 0,
                    last_reported_at: marked,
                });
            }
            Ok(pins)
        };
        match action {
            Watch::List { .. } | Watch::Status { .. } => return merge_children(pins),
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
                if targets.as_ref().is_some_and(|ts| {
                    ts.iter()
                        .any(|t| !implicit.contains(t) && !pins.iter().any(|p| &p.target == t))
                }) {
                    return Err("unknown_pin");
                }
                for target in implicit
                    .iter()
                    .filter(|t| targets.as_ref().is_none_or(|ts| ts.contains(t)))
                {
                    let key = serde_json::to_string(target).map_err(|_| "invalid_target")?;
                    db.execute("INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
                        VALUES(?1,?2,?3,1,?3) ON CONFLICT(scope,setting_key) DO UPDATE SET
                        value_json=excluded.value_json,revision=settings.revision+1,updated_at=excluded.updated_at",
                        params![marks_scope,key,now.to_string()]).map_err(|_| "watch_store_unavailable")?;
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
        "stale" => "stale",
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
        let reason = match code.as_str() {
            "scope_busy"
            | "scope_unavailable"
            | "rollout_unavailable"
            | "invalid_owner_response"
            | "session_unavailable"
            | "invalid_watch_request"
            | "write_unavailable"
            | "owner_unreachable"
            | "owner_adapter_unavailable"
            | "owner_read_unavailable"
            | "unauthorized"
            | "source_unavailable"
            | "native_transcript_unavailable" => code.as_str(),
            _ => "observation_unavailable",
        };
        json!({"status": state, "observationError":reason})
    })
}

pub fn report(list: &str, observations: Vec<(Pin, Value)>, minutes: u32, now: i64) -> Value {
    let mut counts = BTreeMap::new();
    let mut interfaces = Vec::new();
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
        let interface = &snapshot["interfaceQuota"];
        let backends = interface["backends"].as_array();
        let name = interface["interface"]
            .as_str()
            .map(|s| excerpt(s, 24))
            .unwrap_or_else(|| "unknown".into());
        let quota = json!({
            "host":pin.target.host_id,"harness":excerpt(&pin.target.harness,24),"interface":name,
            "model":snapshot["model"].as_str().map(|m|excerpt(m,64)),
            "remaining":interface["remaining"].as_u64(),"known_remaining":interface["known_remaining"].as_u64(),
            "partial":interface["partial"].as_bool(),"unknown_backends":interface["unknown_backends"].as_u64(),
            "observed_accounts":interface["observed_accounts"].as_array().map(Vec::len),"backends":backends.map(Vec::len),"state":interface["state"].as_str().unwrap_or("unknown"),
            "reason":interface["error_class"].as_str().or_else(||backends.and_then(|b|b.iter().find_map(|v|v["error_class"].as_str()))).map(|s|excerpt(s,48))
        });
        let quota_index = interfaces
            .iter()
            .position(|q| q == &quota)
            .unwrap_or_else(|| {
                interfaces.push(quota);
                interfaces.len() - 1
            });
        let mut row = json!({
            "target": pin.target, "goal": excerpt(&pin.goal, 96), "note": excerpt(&pin.note, 96),
            "quotaRef":quota_index,"interfaceQuota":{"interface":name,"remaining":interface["remaining"].as_u64(),"partial":interface["partial"].as_bool()}, "state": state, "lastActivityAt": activity, "ageSeconds": age,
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
        if let Some(reason) = snapshot["observationError"].as_str() {
            row["observationError"] = json!(excerpt(reason, 48));
        }
        if snapshot["failure"].is_object() {
            let f = &snapshot["failure"];
            row["failure"] = json!({"cause":f["cause"].as_str().map(|v|excerpt(v,24)),"class":f["class"].as_str().map(|v|excerpt(v,48)),
                "httpStatus":f["httpStatus"].as_u64(),"message":f["message"].as_str().map(|v|excerpt(v,256))});
        }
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
    let scope_summary = json!({
        "count": rows.len(),
        "complete": true,
        "limitations": [],
        "attribution": "first-writer-wins"
    });
    let mut result = json!({"list":list,"interfaces":interfaces,"summary":summary,"counts":counts,"attention":attention,"scope":scope_summary,"pins":rows.into_iter().map(|(_,v)|v).collect::<Vec<_>>()});
    bound_report(&mut result);
    debug_assert!(result.to_string().len() <= STATUS_BYTES);
    result
}
// Keep a complete row for each pin even when every identifier and error needs JSON escaping.
fn bound_report(report: &mut Value) {
    if report.to_string().len() <= STATUS_BYTES {
        return;
    }
    for interface in report["interfaces"].as_array_mut().into_iter().flatten() {
        for key in ["host", "model", "reason"] {
            if let Some(s) = interface[key].as_str() {
                interface[key] = json!(excerpt(s, 32))
            }
        }
    }
    for pin in report["pins"].as_array_mut().into_iter().flatten() {
        for field in ["note", "goal"] {
            if let Some(s) = pin[field].as_str() {
                pin[field] = json!(excerpt(s, 24));
            }
        }
        for path in ["/lastResult/assistant", "/failure/message"] {
            if let Some(v) = pin.pointer_mut(path)
                && let Some(s) = v.as_str()
            {
                *v = json!(excerpt(s, 48));
            }
        }
    }
}
pub fn implicit_targets(
    scope: Scope,
    caller: Option<&DeliveryPeer>,
    owned: &[OwnedAttribution],
) -> Vec<DeliveryPeer> {
    let visible = selected(scope, caller, owned);
    owned
        .iter()
        .filter(|row| visible.contains(&row.session_ref))
        .map(|row| row.target.clone())
        .collect()
}

pub fn with_plan_summary(mut report: Value, plans: &Value) -> Value {
    let mut quotas = serde_json::Map::new();
    for provider in ["glm", "minimax", "codex"] {
        let row = plans["providers"]
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["provider"] == provider));
        let row = row.unwrap_or(&Value::Null);
        quotas.insert(provider.into(),json!({"state":row["state"].as_str().unwrap_or("unknown"),"used_percent":row["used_percent"].as_f64(),
            "limit_reached":row["limit_reached"].as_bool(),"allowed":row["allowed"].as_bool(),"error_class":row["error_class"].as_str().or_else(||row.is_null().then_some("adapter_unavailable")).map(|s|excerpt(s,48))}));
    }
    report["quotas"] = Value::Object(quotas);
    let mut summary = report["summary"].as_str().unwrap_or("").to_string();
    for q in report["interfaces"].as_array().into_iter().flatten() {
        let name = q["interface"].as_str().unwrap_or("unknown");
        let text = if let Some(n) = q["remaining"].as_u64() {
            format!("{n} calls left")
        } else if q["partial"] == true {
            format!(
                "{} known calls left, {} unknown",
                q["known_remaining"], q["unknown_backends"]
            )
        } else {
            "calls left unknown".into()
        };
        let harness = q["harness"].as_str().unwrap_or("unknown");
        summary.push_str(&format!("; {harness} via {name}: {text}"));
        if let Some(n) = q["backends"].as_u64() {
            summary.push_str(&format!(" across {n} backends"));
        } else if let Some(n) = q["observed_accounts"].as_u64() {
            summary.push_str(&format!(
                " ({n} cached account observations, membership unknown)"
            ));
        }
    }
    let codex = &report["quotas"]["codex"];
    if codex["state"] == "reported"
        && let Some(pct) = codex["used_percent"].as_f64()
    {
        summary.push_str(&format!("; Codex plan {pct}% used"));
        if codex["limit_reached"] == false {
            summary.push_str(", not limited");
        }
    }
    report["summary"] = json!(summary);
    bound_report(&mut report);
    report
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
    fn provider_percent_and_router_capacity_are_independent() {
        let q = json!({"providers":[{"provider":"codex","state":"reported","used_percent":3,"limit_reached":false,"allowed":true}]});
        let report = with_plan_summary(
            report(
                "default",
                vec![(
                    pin(0),
                    json!({"status":"failed","interfaceQuota":{
            "interface":"ocx","state":"unknown","partial":true,"known_remaining":12,"unknown_backends":1,"backends":[{},{}]}}),
                )],
                30,
                10,
            ),
            &q,
        );
        let line = report["summary"].as_str().unwrap();
        assert!(line.contains("Codex plan 3% used, not limited"));
        assert!(line.contains("12 known calls left, 1 unknown"));
        assert_eq!(report["pins"][0]["quotaRef"], 0);
        assert!(report["interfaces"][0]["remaining"].is_null());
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
                (p, json!({"status":"failed","assistant":text,"model":format!("{i}{}",text),
                    "failure":{"class":"http_connection_failed","message":text,"cause":"model_unavailable","httpStatus":503},
                    "interfaceQuota":{"interface":"omniroute","partial":true,"unknown_backends":3,"known_remaining":127}}))
            })
            .collect();
        let r = with_plan_summary(report("default", rows, 30, 1000), &Value::Null);
        assert_eq!(r["pins"].as_array().unwrap().len(), PIN_LIMIT);
        assert!(r.to_string().len() <= STATUS_BYTES);
        assert!(r["pins"][0]["note"].as_str().unwrap().ends_with('…'));
    }
}
