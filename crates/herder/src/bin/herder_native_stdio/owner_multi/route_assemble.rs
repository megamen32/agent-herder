//! Pure answer assembly for routed calls: error payloads, the wait-status
//! verdict, merged listing rows and the final listing shape. No I/O, no clock.
//! The payloads are byte-for-byte what the former `route_call` built.
use super::owner_fleet;
use super::route_decide::BindingView;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use herder::mcp::catalog;
use rmcp::model::CallToolResult;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::port::denied;
use rmcp::model::CallToolResponse;

pub(super) fn self_binding_required() -> CallToolResponse {
    CallToolResult::structured_error(json!({
        "code":"self_binding_required","effect":"none",
        "message":"The caller conversation is not bound to this connection.",
        "correction":"Register the exact native session and pass its session_ref to session.context."
    }))
    .into()
}

/// A routed owner whose adapter is not available, with its startup reason.
pub(super) fn owner_unavailable(host: &str, reason: Option<&str>) -> CallToolResponse {
    let mut value = json!({
        "code":"owner_adapter_unavailable",
        "host":host,
        "effect":"none"
    });
    if let Some(reason) = reason {
        value["reason"] = json!(reason);
    }
    CallToolResult::structured_error(value).into()
}

pub(super) fn ambiguous_listing(views: &[BindingView], candidates: &[usize]) -> CallToolResponse {
    CallToolResult::structured_error(json!({
        "code":"instance_or_session_required","effect":"none",
        "message":"Several instances serve this listing; pass instance_ref.",
        "candidates":candidates.iter().map(|&index| json!({
            "instance_ref":views[index].instance_id,"harness":views[index].harness
        })).collect::<Vec<_>>()
    }))
    .into()
}

pub(super) fn fleet_read_unavailable(failed_sources: &[Value]) -> CallToolResponse {
    CallToolResult::structured_error(json!({
        "code":"fleet_read_unavailable","effect":"none","sources":failed_sources,
        "message":"No configured instance returned a verified read result.",
    }))
    .into()
}

/// One `automation wait_status` answer that passed its shape checks.
#[derive(Debug, PartialEq)]
pub(super) struct WaitItem {
    pub(super) observed: Value,
    /// The migration proof to report, when the owner is configured for one.
    pub(super) migration: Option<Value>,
    pub(super) mapped: bool,
    pub(super) blocked: bool,
}

/// Checks one owner's wait-status answer. Err carries the denial code.
pub(super) fn classify_wait_status(value: &Value) -> Result<WaitItem, &'static str> {
    if value.get("version") != Some(&json!(1))
        || value.get("configured") != Some(&Value::Bool(true))
        || value.get("complete") != Some(&Value::Bool(true))
        || value.get("blocked").and_then(Value::as_bool).is_none()
        || value.get("mapped").and_then(Value::as_bool).is_none()
        || value.get("observedAt").and_then(Value::as_str).is_none()
    {
        return Err("process_wait_unavailable");
    }
    let observed = value.get("observedAt").cloned().unwrap_or(Value::Null);
    let Some(proof) = value.get("migration") else {
        return Err("legacy_migration_unavailable");
    };
    let migration = if proof.get("configured") == Some(&Value::Bool(true)) {
        Some(proof.clone())
    } else if proof.get("configured") != Some(&Value::Bool(false))
        || proof.get("required_epoch") != Some(&Value::Null)
    {
        return Err("legacy_migration_unavailable");
    } else {
        None
    };
    Ok(WaitItem {
        observed,
        migration,
        mapped: value.get("mapped") == Some(&Value::Bool(true)),
        blocked: value.get("blocked") == Some(&Value::Bool(true)),
    })
}

/// The merged wait-status verdict over every owner that serves the harness.
pub(super) fn wait_status_answer(
    count: usize,
    mut mapped: Vec<Value>,
    blocking_unmapped: Option<Value>,
    migrations: Vec<Value>,
    observed: Option<Value>,
) -> Result<Value, &'static str> {
    if count == 0 {
        return Err("harness_authority_not_configured");
    }
    let mut value = if mapped.len() > 1 {
        json!({"version":1,"configured":true,"complete":true,"blocked":true,"reason":"ambiguous_native_session",
            "mapped":true,"sessionRefs":[],"ruleRefs":[],"observedAt":observed})
    } else if let Some(value) = blocking_unmapped {
        value
    } else if let Some(value) = mapped.pop() {
        value
    } else {
        json!({"version":1,"configured":true,"complete":true,"blocked":false,"reason":"native_session_not_registered",
            "mapped":false,"sessionRefs":[],"ruleRefs":[],"observedAt":observed})
    };
    value["migration_authorities"] = json!(migrations);
    Ok(value)
}

pub(super) use herder::application::fleet::meshd::fanout::{merge_rows, source_complete};

/// A paged listing: the cursor must match the snapshot and page boundary.
/// Err carries the denial code.
pub(super) fn paged_answer(
    field: &str,
    args: &Map<String, Value>,
    rows: &[Value],
    sources: &[Value],
    complete: bool,
    principal: &str,
) -> Result<Value, &'static str> {
    let mut ordered: Vec<_> = rows.iter().collect();
    if field == "sessions" {
        // Sort across owner bindings before selecting a page. Sorting only the
        // returned page hides newer sessions from every later binding.
        ordered.sort_by_cached_key(|row| {
            std::cmp::Reverse(
                herder::application::session_children::activity_ms(&row["lastActivity"]),
            )
        });
    }
    let mut scope = args.clone();
    let cursor = scope.remove("cursor");
    let snapshot = URL_SAFE_NO_PAD.encode(Sha256::digest(
        json!([
            principal,
            scope,
            ordered,
            owner_fleet::snapshot_sources(sources)
        ])
        .to_string()
        .as_bytes(),
    ));
    let offset = match cursor.filter(|v| !v.is_null()) {
        Some(cursor) => {
            owner_fleet::offset(&cursor, &snapshot, rows.len()).ok_or("invalid_cursor")?
        }
        None => 0,
    };
    let (total, end) = (rows.len(), offset.saturating_add(50).min(rows.len()));
    let next = (end < total).then(|| URL_SAFE_NO_PAD.encode(json!([snapshot, end]).to_string()));
    let mut result = json!({"total_hits":total,
        "coverage":if complete {"complete"} else {"partial"},"complete":complete && next.is_none(),
        "has_more":next.is_some(),"next_cursor":next,"scope":"configured_owner_instances","sources":sources});
    result[field] = json!(&ordered[offset..end]);
    lift_shared_notes(&mut result);
    Ok(result)
}

/// Lifts a note every answering source carries to the top of the answer once,
/// and removes it from each source. A note only some sources carry stays with them.
pub(super) fn lift_shared_notes(answer: &mut Value) {
    let Some(sources) = answer.get("sources").and_then(Value::as_array).cloned() else {
        return;
    };
    let answering = sources.iter().filter(|source| source.get("result").is_some()).count();
    for key in ["limitations", "searchError"] {
        let carried: Vec<Value> = sources
            .iter()
            .filter_map(|source| source.get("result"))
            .filter_map(|result| result.get(key).cloned())
            .collect();
        let Some(first) = carried.first().cloned() else { continue };
        if carried.len() != answering || carried.iter().any(|value| value != &first) {
            // Differing limitation lists still repeat the general lines every
            // answering source carries: say them once, keep each source's own counts.
            if key == "limitations" && carried.len() == answering {
                lift_shared_lines(answer, &carried);
            }
            continue;
        }
        answer[key] = first;
        if let Some(sources) = answer["sources"].as_array_mut() {
            for result in sources.iter_mut().filter_map(|source| source.get_mut("result")) {
                if let Some(object) = result.as_object_mut() {
                    object.remove(key);
                }
            }
        }
    }
}

/// The limitation lines every answering source carries are the general
/// limitations: lift them to the top once and leave the source's own counts there.
fn lift_shared_lines(answer: &mut Value, carried: &[Value]) {
    let Some(lists) = carried.iter().map(Value::as_array).collect::<Option<Vec<_>>>() else {
        return;
    };
    let Some(first) = lists.first() else { return };
    let shared: Vec<Value> = first
        .iter()
        .filter(|line| lists.iter().all(|list| list.contains(line)))
        .cloned()
        .collect();
    if shared.is_empty() {
        return;
    }
    answer["limitations"] = json!(shared);
    if let Some(sources) = answer["sources"].as_array_mut() {
        for result in sources.iter_mut().filter_map(|source| source.get_mut("result")) {
            let Some(lines) = result.get_mut("limitations").and_then(Value::as_array_mut) else {
                continue;
            };
            lines.retain(|line| !shared.contains(line));
            if lines.is_empty() {
                if let Some(object) = result.as_object_mut() {
                    object.remove("limitations");
                }
            }
        }
    }
}

/// The merged listing without paging: process gauges for rules, indexed
/// hybrid results when asked, and the totals of hit listings.
#[allow(clippy::too_many_arguments)]
pub(super) fn finish_listing(
    field: &str,
    indexed: bool,
    args: &Map<String, Value>,
    rows: &[Value],
    sources: &[Value],
    complete: bool,
    has_more: bool,
    total_hits: u64,
) -> Value {
    let mut complete = complete;
    let mut has_more = has_more;
    let mut value = json!({"complete":complete,"next_cursor":null,"scope":"configured_owner_instances", "sources":sources});
    if field == "rules" {
        let process_rows: Vec<_> = rows
            .iter()
            .filter(|row| row.get("kind").and_then(Value::as_str) == Some("process_completion"))
            .cloned()
            .collect();
        value["process_gauges"] = json!(herder::application::process_diagnostics::list_gauges(
            &process_rows,
            complete
        ));
    }
    value[field] = json!(rows);
    if indexed {
        let dated = ["from", "to"].iter().any(|key| args.get(*key).is_some_and(|value| !value.is_null()));
        let asked = args.get("limit").and_then(Value::as_u64).map(|limit| limit as usize);
        let query = if dated { args.get("query").and_then(Value::as_str).unwrap_or("") } else { "undated" };
        let limit = herder::search::history::result_limit(query, asked).unwrap_or(12);
        let all = value["results"].as_array().unwrap();
        // Where a list of sessions was cut: here, or already by one of the owners.
        let mut next_starts: Vec<_> =
            sources.iter().filter_map(|s| s["result"]["continue_from"].as_str().map(str::to_owned)).collect();
        let mut results = Vec::new();
        for source in ["exact", "semantic"] {
            let mut stage: Vec<_> = all
                .iter()
                .filter(|r| r["source"] == source)
                .cloned()
                .collect();
            stage.sort_by(|a, b| {
                b["score"]
                    .as_f64()
                    .partial_cmp(&a["score"].as_f64())
                    .unwrap_or(std::cmp::Ordering::Equal)
                    // Sessions of a span have no score: they stand in the order they began to work.
                    .then_with(|| a["first_at"].as_str().cmp(&b["first_at"].as_str()))
            });
            if stage.len() > limit {
                has_more = true;
                complete = false;
                next_starts.extend(stage[limit]["first_at"].as_str().map(str::to_owned));
            }
            results.extend(stage.into_iter().take(limit));
        }
        if let Some(next) = next_starts.into_iter().min() {
            value["continue_from"] = json!(next);
        }
        value["mode"] = args.get("mode").cloned().unwrap_or(json!("hybrid"));
        if value["mode"] != "exact" {
            value["semantic"] = json!(if sources
                .iter()
                .any(|r| r.get("error").is_some() || r["result"]["semantic"] == "unavailable")
            {
                "unavailable"
            } else {
                "available"
            });
        }
        // The rows of a span quote several messages each; a second copy of them would only be longer.
        value["hits"] = json!(
            results
                .iter()
                .filter(|_| !dated)
                .map(|r| json!({"session_ref":r["session_ref"],"excerpt":r["excerpt"]}))
                .collect::<Vec<_>>()
        );
        value["results"] = json!(results);
        value["complete"] = json!(complete);
    }
    if field == "hits" || indexed {
        value["total_hits"] = json!(total_hits);
        value["has_more"] = json!(has_more);
        value["coverage"] = json!(if complete { "complete" } else { "partial" });
    }
    lift_shared_notes(&mut value);
    value
}

/// The dispatched wait-status request for one routed call, when it is valid.
pub(super) fn wait_status_target(routed: Value) -> Option<(String, Option<String>)> {
    let catalog::Dispatched {
        request:
            catalog::Request::Automation(catalog::Automation::WaitStatus {
                harness, node_ref, ..
            }),
        ..
    } = catalog::dispatch("automation_wait_status", routed).ok()?
    else {
        return None;
    };
    Some((harness, node_ref))
}

/// The arguments sent to the wait-status dispatch: the call without `action`.
pub(super) fn wait_status_arguments(args: &Map<String, Value>) -> Value {
    let mut routed = Value::Object(args.clone());
    routed
        .as_object_mut()
        .expect("object arguments")
        .remove("action");
    routed
}

/// `account` and `since` of a quota question; `None` when it is malformed.
pub(super) fn model_quotas_arguments(mut args: Map<String, Value>) -> Option<(Option<String>, Option<String>)> {
    args.remove("action");
    match catalog::dispatch("discover_model_quotas", Value::Object(args)).ok()?.request {
        catalog::Request::Discover(catalog::Discover::ModelQuotas { account, since }) => Some((account, since)),
        _ => None,
    }
}

pub(super) fn invalid_request() -> CallToolResponse {
    denied("invalid_request")
}
