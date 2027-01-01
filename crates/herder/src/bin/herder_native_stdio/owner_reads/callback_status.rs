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

/// Only used after the request has passed its fresh session grant check.
pub(in super::super) fn receipts(policy: &super::OwnerPolicy, child: &str) -> super::ReadResult<Vec<Value>> {
    policy.callback_cache.receipts(&policy.db, child, || {
        super::read_store(policy).and_then(|db| {
            herder::application::completion::session_callbacks(&db, child)
                .map_err(|_| "scope_unavailable")
        })
    })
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
    let Ok(db) = super::read_store(policy) else { return Some(error("scope_unavailable")); };
    let Ok((receipts, scan_complete)) = herder::application::completion::pending_callback_rows(
        &db, &policy.principal.0, &instance.node.0, &instance.instance_id, &policy.generation,
        (MAX_WAIT_RECEIPTS + 1) as u32)
        else { return Some(error("scope_unavailable")); };
    // Pending, registered and armed sources share the same checked owner read
    // snapshot. Failed optional sources make the graph incomplete, not empty.
    let candidates = super::registered_callback_waits::read_candidates(&db, policy, instance, MAX_WAIT_RECEIPTS);
    let mut grants = std::collections::BTreeMap::new();
    let mut may_read = |reference: &str| *grants.entry(reference.to_owned())
        .or_insert_with(|| authorize(identity, policy, instance, &SessionRef(reference.to_owned())).is_ok());
    let mut pending = scoped_listing(&receipts, &mut may_read);
    if !scan_complete { pending["complete"] = json!(false); }
    let already_queued = pending_wait_pairs(&pending);
    let armed = ScopedAuthority::new(policy.db.clone(), policy.gate.clone(), policy.generation.clone())
        .map_err(|_| "scope_unavailable")
        .and_then(|authority| herder::application::scoped_stop::wait_automation::armed_session_wait_edges(
            &authority, &db, &policy.principal.0, instance, &policy.harness, &already_queued, &mut may_read))
        .unwrap_or_else(|_| json!({"scope":"authorized_armed_session_waits","edges":[],"complete":false}));
    drop(db);
    let (registered, registered_complete) = candidates
        .map(|candidates| super::registered_callback_waits::project(identity, policy, instance, candidates))
        .unwrap_or_else(|_| (Vec::new(), false));
    let mut page = merge_wait_sources(pending, registered, registered_complete, armed);
    // Labels are optional and only come from each already-authorized endpoint's
    // stored declaration, not a native inventory command or reference parsing.
    if let Ok(db) = super::read_store(policy) {
        let mut labels = std::collections::BTreeMap::new();
        annotate_wait_labels(&mut page, |reference| labels.entry(reference.to_owned())
            .or_insert_with(|| {
                if !may_read(reference) { return Value::Null; }
                registration::read_workspace(&db, &SessionRef(reference.to_owned())).ok()
                    .and_then(|state| state.workspace.as_ref().map(wait_label)).unwrap_or(Value::Null)
            }).clone());
    }
    Some(CallToolResult::structured(page))
}

fn wait_label(workspace: &catalog::SessionWorkspace) -> Value {
    let mut label = json!({});
    let project = workspace.project_ref.as_deref().unwrap_or(&workspace.path)
        .trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("");
    if !project.is_empty() && project.len() <= 160 && !project.chars().any(char::is_control) {
        label["project"] = json!(project);
    }
    if let Some(purpose) = workspace.purpose.as_deref().and_then(|v| v.lines().next())
        .map(str::trim).filter(|v| !v.is_empty() && !v.chars().any(char::is_control)) {
        let bounded: String = purpose.chars().take(120).collect();
        label["purpose"] = json!(bounded);
    }
    label
}

fn annotate_wait_labels(page: &mut Value, mut label: impl FnMut(&str) -> Value) {
    for edge in page["external_waits"].as_array_mut().into_iter().flatten() {
        let value = edge["waiter"].as_str().map(&mut label).unwrap_or(Value::Null);
        if value.as_object().is_some_and(|v| !v.is_empty()) {edge["waiter_label"] = value;}
    }
    for row in page["sessions"].as_array_mut().into_iter().flatten() {
        let value = row["session_ref"].as_str().map(&mut label).unwrap_or(Value::Null);
        if value.as_object().is_some_and(|v| !v.is_empty()) { row["label"] = value; }
        for edge in row["callback_wait_graph"]["edges"].as_array_mut().into_iter().flatten() {
            let value = edge["waiter"].as_str().map(&mut label).unwrap_or(Value::Null);
            if value.as_object().is_some_and(|v| !v.is_empty()) { edge["waiter_label"] = value; }
        }
    }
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

// Only data from the three authorized, bounded owner projections enters this
// join. One pair stays one graph edge, even if several sources report it.
fn pending_wait_pairs(page: &Value) -> std::collections::BTreeSet<(String, String)> {
    page["sessions"].as_array().into_iter().flatten()
        .flat_map(|row| row["callback_wait_graph"]["edges"].as_array().into_iter().flatten())
        .filter_map(|edge| Some((edge["waiter"].as_str()?.to_owned(), edge["target"].as_str()?.to_owned())))
        .collect()
}

fn merge_wait_sources(mut page: Value, registered: Vec<Value>, registered_complete: bool, armed: Value) -> Value {
    use std::collections::BTreeMap;
    let mut complete = page["complete"] == true && registered_complete && armed["scope"] == "authorized_armed_session_waits" && armed["complete"] == true;
    let pending = pending_wait_pairs(&page);
    let mut added = BTreeMap::<(String, String), (u64, bool)>::new();
    let valid_ref = |r: &str| !r.is_empty() && r.len() <= 4096 && !r.chars().any(char::is_control);
    let pair = |edge: &Value| {
        let waiter = edge["waiter"].as_str().filter(|r| valid_ref(r))?;
        let target = edge["target"].as_str().filter(|r| valid_ref(r) && *r != waiter)?;
        Some((waiter.to_owned(), target.to_owned()))
    };
    complete &= registered.len() <= MAX_WAIT_RECEIPTS;
    for edge in registered.iter().take(MAX_WAIT_RECEIPTS) {
        match pair(edge).filter(|_| edge["registered"] == 1) {
            Some(key) => added.entry(key).or_default().0 += 1,
            None => complete = false,
        }
    }
    if let Some(edges) = armed["edges"].as_array().filter(|_| armed["scope"] == "authorized_armed_session_waits") {
        complete &= edges.len() <= MAX_WAIT_RECEIPTS;
        for edge in edges.iter().take(MAX_WAIT_RECEIPTS) {
            match pair(edge).filter(|_| edge["armed"] == true) {
                Some(key) if !pending.contains(&key) => added.entry(key).or_default().1 = true,
                Some(_) => {}, // a currently queued pair is already visible
                None => complete = false,
            }
        }
    } else { complete = false; }
    let mut external = herder::application::scoped_stop::wait_automation::ExternalWaitProjection::default();
    let limit = herder::application::scoped_stop::wait_automation::EXTERNAL_WAIT_LIMIT;
    if let Some(rows) = armed["external_waits"].as_array().filter(|_| armed["scope"] == "authorized_armed_session_waits") {
        complete &= rows.len() <= limit;
        for row in rows.iter().take(limit) {
            // The generic canonical wait source never has the stronger process grant.
            complete &= matches!(row["kind"].as_str(),Some("timer"|"workflow_run")) && external.insert(row);
        }
    } else {complete = false;}
    page["external_waits"] = json!(external.into_rows());
    let Some(sessions) = page["sessions"].as_array_mut() else {
        return json!({"sessions":[],"complete":false,"next_cursor":null,"scope":"authorized_callback_waits"});
    };
    for ((waiter, target), (registered, armed)) in added {
        let index = sessions.iter().position(|row| row["session_ref"] == target).unwrap_or_else(|| {
            sessions.push(json!({"session_ref":target,"callback_wait_graph":{"scope":"authorized_child_instance","complete":true,"edges":[]}}));
            sessions.len() - 1
        });
        let Some(edges) = sessions[index]["callback_wait_graph"]["edges"].as_array_mut() else { complete = false; continue };
        let index = edges.iter().position(|row| row["waiter"] == waiter).unwrap_or_else(|| {
            edges.push(json!({"waiter":waiter,"target":target,"queued":0,"in_flight":0}));
            edges.len() - 1
        });
        if registered != 0 { edges[index]["registered"] = json!(registered); }
        if armed { edges[index]["armed"] = json!(1); }
    }
    sessions.sort_by(|a,b| a["session_ref"].as_str().cmp(&b["session_ref"].as_str()));
    for row in sessions {
        if let Some(edges) = row["callback_wait_graph"]["edges"].as_array_mut() {
            edges.sort_by(|a,b| a["waiter"].as_str().cmp(&b["waiter"].as_str()));
        }
        if !complete { row["callback_wait_graph"]["complete"] = json!(false); }
    }
    page["complete"] = json!(complete);
    page
}

pub(in super::super) fn observe(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    child: &str,
    observation: Value,
) -> Value {
    let receipts = receipts(policy, child);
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

#[test]
fn scoped_wait_sources_merge_distinct_pair_and_only_authorized_projection_fields() {
    let pending = scoped_listing(&[json!({"child":"c","parent":"p","state":"queued","finished":false})], |_| true);
    let registered = vec![json!({"waiter":"p","target":"c","registered":1,"raw":"secret"}),
        json!({"waiter":"p","target":"c","registered":1}),json!({"waiter":"r","target":"c","registered":1}),
        json!({"waiter":"not-valid","target":"bad","registered":null})];
    let armed = json!({"scope":"authorized_armed_session_waits","complete":true,"edges":[
        {"waiter":"p","target":"c","armed":true},{"waiter":"r","target":"c","armed":true},
        {"waiter":"r","target":"c","armed":true},{"waiter":"q","target":"other","armed":true}]});
    let merged = merge_wait_sources(pending, registered, true, armed);
    assert_eq!(merged["complete"], false);
    assert_eq!(merged["sessions"].as_array().unwrap().len(),2);
    let edges = &merged["sessions"][0]["callback_wait_graph"]["edges"];
    assert_eq!(edges, &json!([
        {"waiter":"p","target":"c","queued":1,"in_flight":0,"registered":2},
        {"waiter":"r","target":"c","queued":0,"in_flight":0,"registered":1,"armed":1}]));
    assert_eq!(merged["sessions"][1]["callback_wait_graph"]["edges"], json!([
        {"waiter":"q","target":"other","queued":0,"in_flight":0,"armed":1}]));
    assert!(!merged.to_string().contains("secret"));
    assert!(!merged.to_string().contains("not-valid"));
}

#[test]
fn combined_wait_source_completeness_cannot_certify_any_row_from_a_partial_snapshot() {
    let pending = scoped_listing(&[
        json!({"child":"c","parent":"p","state":"queued","finished":false}),
        json!({"child":"p","parent":"c","state":"queued","finished":false}),
    ], |_| true);
    let armed = json!({"scope":"authorized_armed_session_waits","complete":true,"edges":[],"external_waits":[]});
    for complete in [true, false] {
        let merged = merge_wait_sources(pending.clone(), vec![], complete, armed.clone());
        assert_eq!(merged["complete"], complete);
        let rows = merged["sessions"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row["callback_wait_graph"]["complete"], complete);
            assert_eq!(row["callback_wait_graph"]["edges"].as_array().unwrap().len(), 1);
        }
    }
}

#[test]
fn wait_label_uses_declared_project_leaf_and_bounded_purpose_not_native_id() {
    let workspace = catalog::SessionWorkspace {
        node_ref: "private-node".into(), path: "/private/worktree".into(),
        project_ref: Some("/private/agent-herder".into()),
        purpose: Some("Review release\nnot a label".into()),
    };
    assert_eq!(wait_label(&workspace), json!({"project":"agent-herder","purpose":"Review release"}));
    let workspace = catalog::SessionWorkspace { project_ref: Some("project-name".into()), purpose: None, ..workspace };
    assert_eq!(wait_label(&workspace), json!({"project":"project-name"}));
}

#[test]
fn explicit_native_wait_label_never_uses_preview_or_foreign_session() {
    let source = json!({"id":"native-id","title":"Actual conversation","cwd":"/private/agent-herder","preview":"first user text","assistant":"private answer"});
    assert_eq!(super::wait_labels::metadata_label("canonical","native-id", &source),json!({"project":"agent-herder","title":"Actual conversation"}));
    assert_eq!(super::wait_labels::metadata_label("canonical","wrong-id",&source),Value::Null);
    let no_title = json!({"id":"native-id","preview":"private first turn","title":"native-id","cwd":"/private/agent-herder"});
    assert_eq!(super::wait_labels::metadata_label("canonical","native-id",&no_title),json!({"project":"agent-herder"}));
    let raw = json!({"id":"native-id","title":"canonical","preview":"private content"});
    assert_eq!(super::wait_labels::metadata_label("canonical","native-id",&raw),json!({}));
}

#[test]
fn owner_wait_map_keeps_only_typed_external_fields_without_synthetic_sessions() {
    let pending = scoped_listing(&[], |_| true);
    let timer = json!({"waiter":"owner","kind":"timer","target_ref":"rule","due_unix_ms":123,"raw":"private timer"});
    let armed = json!({"scope":"authorized_armed_session_waits","complete":true,"edges":[],"external_waits":[
        timer.clone(),timer,{"waiter":"owner","kind":"workflow_run","target_ref":"run","payload":"private workflow"},
        {"waiter":"owner","kind":"process","target_ref":"forbidden"},
        {"waiter":"owner","kind":"timer","target_ref":"wrong","due_unix_ms":"bad"}]});
    let merged=merge_wait_sources(pending,vec![],true,armed);
    assert_eq!(merged["sessions"],json!([]));
    assert_eq!(merged["complete"],false);
    assert_eq!(merged["external_waits"],json!([
        {"waiter":"owner","kind":"timer","target_ref":"rule","due_unix_ms":123},
        {"waiter":"owner","kind":"workflow_run","target_ref":"run"}]));
    assert!(!merged.to_string().contains("private"));
    assert!(!merged.to_string().contains("forbidden"));
}

#[test]
fn scoped_listing_keeps_owned_receipt_after_foreign_history_and_marks_corruption() {
    use herder::application::completion::outbox_key;
    let f = super::tests::Fixture::new();
    let instance = &f.policy.instance;
    f.create("alice", "child", instance, "native-child");
    f.create("alice", "parent", instance, "native-parent");
    f.create("bob", "foreign", instance, "native-foreign");
    let mut writer = Writer::open_file(&f.policy.db).unwrap();
    let mut put = |child: &str, parent: &str, turn: &str, ready: u64| {
        let key = outbox_key(child, turn);
        let row = json!({"item":{"child":child,"parent":parent,"event_id":turn,"request_key":key,"payload":{}},
            "attempts":0,"ready_at":ready,"finished":false});
        writer.put_setting_once("completion-outbox-v1", &key, &row.to_string(), "now").unwrap();
    };
    for i in 0..MAX_WAIT_RECEIPTS+1 {
        put("foreign", "parent", &format!("foreign-{i}"), 0);
    }
    put("child", "parent", "visible", 10);
    drop(put);
    drop(writer);
    let listing = || super::tests::payload(f.invoke(catalog::dispatch("session_list", json!({
        "scope":"callback_waits"
    })).unwrap().request, |_, _| panic!("listing must not probe native harness")));
    let expected = json!([{"waiter":"parent","target":"child","queued":1,"in_flight":0}]);
    let result = listing();
    assert_eq!(result["sessions"][0]["session_ref"], "child");
    assert_eq!(result["sessions"][0]["callback_wait_graph"]["edges"], expected);
    assert_eq!(result["complete"], true);
    assert!(!result.to_string().contains("foreign"));
    // The unknown child of a broken row cannot prove a complete snapshot.
    let mut writer = Writer::open_file(&f.policy.db).unwrap();
    writer.put_setting_once("completion-outbox-v1", "corrupt", "{", "now").unwrap();
    drop(writer);
    let result = listing();
    assert_eq!(result["complete"], false);
    assert_eq!(result["sessions"][0]["callback_wait_graph"]["edges"], expected);
    assert!(!result.to_string().contains("corrupt"));
}
