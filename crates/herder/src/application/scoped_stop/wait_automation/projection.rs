//! A bounded read-only graph of actual durable armed canonical waits.
//! No wake messages, native records, authority tokens or private rule payloads
//! leave the projection. Every visible waiter needs the current read grant.
use super::*;
#[path = "projection_filter.rs"]
mod filter;
use filter::{ExternalWaits, insert_distinct, insert_external, pending};

const MAX_RULES: usize = 256;
const MAX_EDGES: usize = 256;
const MAX_READ_GRANTS: usize = MAX_EDGES * 2;

/// The supplied connection is the owner's checked, read-only snapshot. An
/// edge is distinct from callback delivery: `armed` is a boolean, never a
/// synthetic queued receipt. The caller supplies already-visible pairs and
/// the same canonical session read authorization used by the owner facade.
/// Cross-instance dependencies cannot be proved by this local snapshot.
pub fn armed_session_wait_edges(
    authority: &ScopedAuthority,
    connection: &rusqlite::Connection,
    principal: &str,
    instance: &InstanceRef,
    harness: &str,
    already_queued: &BTreeSet<(String, String)>,
    mut authorize: impl FnMut(&str) -> bool,
) -> std::result::Result<Value, &'static str> {
    if connection.is_autocommit() {
        return Err("scope_unavailable");
    }
    let scope = wait_sources::SnapshotProofScope::new(authority, principal, instance, harness)?;
    // One snapshot joins the actual rule/state pair. Never infer armed from a
    // registration without its validated state, nor scan another principal.
    let mut statement = connection
        .prepare(
            "SELECT r.setting_key,r.value_json,s.value_json FROM settings r
         LEFT JOIN settings s ON s.scope=r.scope AND s.setting_key='state:'||substr(r.setting_key,6)
         WHERE r.scope=?1 AND substr(r.setting_key,1,5)='rule:'
         ORDER BY r.setting_key LIMIT ?2",
        )
        .map_err(|_| "store_unavailable")?;
    let mut rows = statement
        .query(rusqlite::params![
            WaitAutomationApplication::scope(principal),
            (MAX_RULES + 1) as u32
        ])
        .map_err(|_| "store_unavailable")?;
    let mut complete = true;
    let mut edges = BTreeSet::new();
    // External wait targets are not sessions: keep their canonical rule/run
    // references in a separate typed collection. Only the durable armed
    // state is observed here; a run's live status is not inferred.
    let mut external = ExternalWaits::new();
    let mut grants = BTreeMap::<String, bool>::new();
    let mut seen = 0;
    while let Some(row) = rows.next().map_err(|_| "store_unavailable")? {
        if seen == MAX_RULES {
            complete = false;
            break;
        }
        seen += 1;
        let (Ok(key), Ok(raw)) = (row.get::<_, String>(0), row.get::<_, String>(1)) else {
            complete = false;
            continue;
        };
        let Some(reference) = key.strip_prefix("rule:") else {
            complete = false;
            continue;
        };
        let Ok(rule) = WaitAutomationApplication::decode_rule(&raw, principal, Some(reference))
        else {
            complete = false;
            continue;
        };
        if &rule.target.owner.address().instance != instance {
            continue;
        }
        if !matches!(
            &rule.rule,
            catalog::AutomationRule::SessionCompletion { .. }
                | catalog::AutomationRule::Timer { .. }
                | catalog::AutomationRule::WorkflowRunCompletion { .. }
        ) {
            continue;
        }
        let Ok(Some(state_raw)) = row.get::<_, Option<String>>(2) else {
            complete = false;
            continue;
        };
        let Ok(state) = WaitAutomationApplication::decode_state(&state_raw, &rule) else {
            complete = false;
            continue;
        };
        if !pending(&state.phase, state.wake_cancelled, false) {
            continue;
        }
        if WaitAutomationApplication::validate_request(&rule.rule, &rule.request_key).is_err()
            || !wait_sources::valid_id(&rule.session_ref)
            || scope.validate(connection, &rule.target, true).is_err()
        {
            complete = false;
            continue;
        }
        let catalog::AutomationRule::SessionCompletion {
            dependencies: refs, ..
        } = &rule.rule
        else {
            // Same checked waiter grant as the session edges. Workflow and
            // timer references already belong to this admitted rule (and are
            // readable through the existing authorized automation_get).
            // Project no wake message, arguments, or workflow result.
            if !rule.dependencies.is_empty() || !rule.next_dependencies.is_empty() {
                complete = false;
                continue;
            }
            if !grants.contains_key(&rule.session_ref) && grants.len() >= MAX_READ_GRANTS {
                complete = false;
                continue;
            }
            if !*grants.entry(rule.session_ref.clone()).or_insert_with(|| authorize(&rule.session_ref)) {
                complete = false;
                continue;
            }
            let target = match &rule.rule {
                catalog::AutomationRule::Timer { .. } => rule.due_unix_ms
                    .map(|due| ("timer", rule.rule_ref.clone(), Some(due))),
                catalog::AutomationRule::WorkflowRunCompletion { run_id, .. } if wait_sources::valid_id(run_id) => {
                    Some(("workflow_run", run_id.clone(), None))
                }
                _ => None,
            };
            let Some((kind, target, due)) = target else {
                complete = false;
                continue;
            };
            complete &= insert_external(
                &mut external, rule.session_ref.clone(), kind, target, due, MAX_EDGES,
            );
            continue;
        };
        let declared: BTreeSet<_> = refs.iter().map(String::as_str).collect();
        let captured: BTreeSet<_> = rule
            .dependencies
            .iter()
            .map(|p| p.session_ref.as_str())
            .collect();
        if declared != captured
            || captured.len() != rule.dependencies.len()
            || rule.dependencies.iter().any(|p| p.native_turn.is_none())
            || rule
                .next_dependencies
                .iter()
                .any(|r| !captured.contains(r.as_str()))
        {
            complete = false;
            continue;
        }
        for dependency in &rule.dependencies {
            if !pending(
                &state.phase,
                state.wake_cancelled,
                state
                    .completed_dependencies
                    .contains_key(&dependency.session_ref),
            ) {
                continue;
            }
            if dependency.session_ref == rule.session_ref
                || &dependency.owner.address().instance != instance
                || scope.validate(connection, dependency, true).is_err()
            {
                complete = false;
                continue;
            }
            let pair = (rule.session_ref.clone(), dependency.session_ref.clone());
            if edges.contains(&pair) {
                continue;
            }
            let mut allowed = true;
            for endpoint in [&pair.0, &pair.1] {
                if !grants.contains_key(endpoint) && grants.len() >= MAX_READ_GRANTS {
                    allowed = false;
                    break;
                }
                allowed &= *grants
                    .entry(endpoint.clone())
                    .or_insert_with(|| authorize(endpoint));
                if !allowed {
                    break;
                }
            }
            if !allowed {
                complete = false;
                continue;
            }
            complete &= insert_distinct(&mut edges, already_queued, pair, MAX_EDGES);
        }
    }
    let edges: Vec<_> = edges
        .into_iter()
        .map(|(waiter, target)| json!({"waiter":waiter,"target":target,"armed":true}))
        .collect();
    let external_waits: Vec<_> = external.into_iter().map(|((waiter, kind, target_ref), due)| {
        let mut row = json!({"waiter":waiter,"kind":kind,"target_ref":target_ref});
        if let Some(due) = due {
            row["due_unix_ms"] = json!(due);
        }
        row
    }).collect();
    Ok(json!({"scope":"authorized_armed_session_waits","edges":edges,"external_waits":external_waits,"complete":complete}))
}
