use super::*;

pub(in super::super) fn status_from_session<E, F>(
    identity: &ConnectionIdentity,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    native: &F,
) -> Option<CallToolResult>
where
    E: Into<ReadFailure>,
    F: Fn(&str, Value) -> Result<Value, E>,
{
    let catalog::Request::Export(catalog::Export::Export { session_ref, options, .. }) = request else {
        return None;
    };
    if !options.observation_only {
        return None;
    }
    let (canonical, address, _) = match authorize_reference(identity, policy, instance, session_ref) {
        Ok(value) => value,
        Err(code) => return Some(error(code)),
    };
    let read = native("getSession", json!({"id": address.native_session_id})).map_err(Into::into);
    let snapshot = owner_status::session_snapshot(
        &policy.harness, &instance.instance_id, &address.native_session_id, read,
    );
    Some(CallToolResult::structured(observe(identity, policy, instance, &canonical.0, snapshot)))
}

// A projection of pending delivery receipts, not an assertion that the
// parent is idle or a complete fleet-wide wait graph. Each endpoint must be
// independently readable from this same owner instance at observation time.
const MAX_WAIT_RECEIPTS: usize = 256;
const MAX_WAIT_PARENTS: usize = 32;

fn wait_projection(child: &str, receipts: &[Value], mut authorized: impl FnMut(&str) -> bool) -> Value {
    use std::collections::{BTreeMap, BTreeSet};
    let valid_ref = |r: &str| !r.is_empty() && r.len() <= 4096 && !r.chars().any(char::is_control);
    let mut complete = receipts.len() <= MAX_WAIT_RECEIPTS;
    let mut edges = BTreeMap::<&str, (usize, usize)>::new();
    let mut refused = BTreeSet::<&str>::new();
    if !valid_ref(child) {
        return json!({"scope":"authorized_child_instance","complete":false,"edges":[]});
    }
    let mut verified_child = false;
    for row in receipts.iter().take(MAX_WAIT_RECEIPTS) {
        let in_flight = match (row["state"].as_str(), row["finished"].as_bool()) {
            (Some("acked" | "failed"), Some(true)) => continue,
            (Some("queued"), Some(false)) => false,
            (Some("sent"), Some(false)) => true,
            // Unknown/malformed is not a waiting edge or proof of its absence.
            _ => { complete = false; continue; }
        };
        let Some(parent) = row["parent"].as_str() else { complete = false; continue };
        if row["child"].as_str() != Some(child) || !valid_ref(parent) || parent == child {
            complete = false;
            continue;
        }
        // Receipts may refer to a different instance/owner or a deleted
        // session. Do not disclose its reference, even as a disconnected node.
        if !verified_child {
            if !authorized(child) {
                return json!({"scope":"authorized_child_instance","complete":false,"edges":[]});
            }
            verified_child = true;
        }
        if refused.contains(parent) {
            complete = false;
            continue;
        }
        if !edges.contains_key(parent) {
            if edges.len() + refused.len() >= MAX_WAIT_PARENTS {
                complete = false;
                continue;
            }
            if !authorized(parent) {
                refused.insert(parent);
                complete = false;
                continue;
            }
        }
        let edge = edges.entry(parent).or_default();
        if in_flight { edge.1 += 1; } else { edge.0 += 1; }
    }
    let edges: Vec<_> = edges.into_iter().map(|(parent, (queued, in_flight))|
        json!({"waiter":parent,"target":child,"queued":queued,"in_flight":in_flight})
    ).collect();
    json!({"scope":"authorized_child_instance","complete":complete,"edges":edges})
}

pub(in super::super) fn wait_graph(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    child: &str,
    receipts: &[Value],
) -> Value {
    // These are stored canonical SessionRefs, not candidates for native-ID
    // resolution. A failed canonical grant must remain a refusal.
    wait_projection(child, receipts, |reference|
        authorize(identity, policy, instance, &SessionRef(reference.to_owned())).is_ok())
}

// Special session-list view for the wait map: only bounded pending
// callbacks, no native inventory probes or receipt payload in the result.
pub(super) fn scope_list(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    request: &catalog::Request,
) -> Option<CallToolResult> {
    let catalog::Request::Sessions(catalog::Sessions::List {
        scope: Some(scope), project_ref, node_ref, instance_ref, cursor,
        archived, parent, status, cost_days, ..
    }) = request else { return None };
    if scope != "callback_waits" { return None; }
    if !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal)
        || instance != &policy.instance {
        return Some(error("unauthorized"));
    }
    if project_ref.is_some() || parent.is_some() || archived.is_some() || status.is_some()
        || cost_days.is_some() || cursor.is_some()
        || node_ref.as_ref().is_some_and(|node| node != &instance.node.0)
        || instance_ref.as_ref().is_some_and(|name| name != &instance.instance_id) {
        return Some(error("unsupported_scope"));
    }
    let Ok(receipts) = super::read_store(policy).and_then(|db|
        herder::application::completion::pending_callback_rows(&db, (MAX_WAIT_RECEIPTS + 1) as u32)
            .map_err(|_| "scope_unavailable")) else { return Some(error("scope_unavailable")); };
    let mut grants = std::collections::BTreeMap::new();
    let result = scoped_listing(&receipts, |reference| *grants.entry(reference.to_owned())
        .or_insert_with(|| authorize(identity, policy, instance, &SessionRef(reference.to_owned())).is_ok()));
    Some(CallToolResult::structured(result))
}

fn scoped_listing(receipts: &[Value], mut authorized: impl FnMut(&str) -> bool) -> Value {
    let mut by_child = std::collections::BTreeMap::<&str, Vec<Value>>::new();
    let mut complete = receipts.len() <= MAX_WAIT_RECEIPTS;
    for row in receipts.iter().take(MAX_WAIT_RECEIPTS) {
        if let Some(child) = row["child"].as_str() {
            by_child.entry(child).or_default().push(row.clone());
        } else { complete = false; }
    }
    let mut sessions = Vec::new();
    for (child, rows) in by_child {
        let graph = wait_projection(child, &rows, &mut authorized);
        complete &= graph["complete"] == true;
        if graph["edges"].as_array().is_some_and(|edges| !edges.is_empty()) {
            sessions.push(json!({"session_ref":child,"callback_wait_graph":graph}));
        }
    }
    json!({"sessions":sessions,"complete":complete,"next_cursor":null,"scope":"authorized_callback_waits"})
}

pub(in super::super) fn observe(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    child: &str,
    observation: Value,
) -> Value {
    let receipts = super::read_store(policy).and_then(|db| {
        herder::application::completion::session_callbacks(&db, child)
            .map_err(|_| "scope_unavailable")
    });
    project(observation, child, receipts, |reference|
        authorize(identity, policy, instance, &SessionRef(reference.to_owned())).is_ok())
}

fn project(
    mut observation: Value,
    child: &str,
    receipts: super::ReadResult<Vec<Value>>,
    authorize_ref: impl FnMut(&str) -> bool,
) -> Value {
    observation["session_ref"] = json!(child);
    let (rows, graph) = match receipts {
        Ok(rows) => {
            let graph = wait_projection(child, &rows, authorize_ref);
            (rows, graph)
        },
        Err(code) => {
            observation["callback_warning"] = json!(code);
            (Vec::new(), json!({"scope":"authorized_child_instance","complete":false,"edges":[]}))
        }
    };
    observation["callbacks"] = Value::Array(rows);
    observation["callback_wait_graph"] = graph;
    observation
}

#[test]
fn handoff_delivery_authoritative_projection() {
    let observed = json!({"status":"idle","session_ref":"wrong","callbacks":[{"state":"acked"}],
        "model":"fixture-model","lastActivityAt":100,"status_authoritative":true,
        "limit":42,"meta":{"contextTokens":12,"cutChars":3,"turnTimes":[10]}});
    let receipts = vec![json!({"child":"c","parent":"p","state":"acked","finished":true})];
    assert_eq!(
        project(observed.clone(), "c", Ok(receipts.clone()), |r| r == "c"),
        json!({"status":"idle","session_ref":"c","callbacks":receipts,
            "callback_wait_graph":{"scope":"authorized_child_instance","complete":true,"edges":[]},
            "model":"fixture-model","lastActivityAt":100,"status_authoritative":true,
            "limit":42,"meta":{"contextTokens":12,"cutChars":3,"turnTimes":[10]}})
    );
    let unavailable = project(observed, "c", Err("scope_unavailable"), |_| false);
    assert_eq!(unavailable["callbacks"], json!([]));
    assert_eq!(unavailable["callback_warning"], "scope_unavailable");
    assert_eq!(unavailable["callback_wait_graph"], json!({"scope":"authorized_child_instance","complete":false,"edges":[]}));
}

#[test]
fn callback_wait_projection_is_bounded_and_never_uses_unverified_refs() {
    let row = |parent: &str, child: &str, state: &str, finished: bool| {
        json!({"child":child,"parent":parent,"state":state,"finished":finished,
            "receipt":{"message":"fictional-private-error"}})
    };
    let receipts = vec![row("p", "c", "queued", false),row("p", "c", "sent", false),
        row("foreign", "c", "queued", false),row("p", "wrong", "queued", false),
        row("p", "c", "unknown", false)];
    assert_eq!(wait_projection("c", &receipts, |r| matches!(r, "c" | "p")), json!({
        "scope":"authorized_child_instance","complete":false,
        "edges":[{"waiter":"p","target":"c","queued":1,"in_flight":1}]}));
    assert_eq!(wait_projection("c", &receipts, |_| false), json!({
        "scope":"authorized_child_instance","complete":false,"edges":[]}));
    let repeated = vec![row("p", "c", "queued", false); MAX_WAIT_RECEIPTS + 1];
    let mut calls = 0;
    let graph = wait_projection("c", &repeated, |_| { calls += 1; true });
    assert_eq!(calls, 2);
    assert_eq!(graph["complete"], false);
    assert_eq!(graph["edges"][0]["queued"], MAX_WAIT_RECEIPTS);
    let many: Vec<_> = (0..MAX_WAIT_PARENTS + 1)
        .map(|i| row(&format!("p-{i}"), "c", "queued", false)).collect();
    let mut calls = 0;
    let graph = wait_projection("c", &many, |_| { calls += 1; true });
    assert_eq!(calls, MAX_WAIT_PARENTS + 1); // child + bounded distinct parents
    assert_eq!(graph["complete"], false);
    assert_eq!(graph["edges"].as_array().unwrap().len(), MAX_WAIT_PARENTS);
}
