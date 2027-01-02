use super::*;
use herder::{
    adapters::opencode::read::OpenCodeSessionReader,
    application::scoped_stop::registration::discovery::ActiveSync,
};
use std::collections::BTreeSet;

pub(in super::super) async fn native_opencode_registered_list(
    identity: &ConnectionIdentity,
    launcher_session: Option<&DeliveryPeer>,
    request: &catalog::Request,
    policy: &OwnerPolicy,
    reader: OpenCodeSessionReader,
    refresh: impl FnOnce(BTreeSet<String>) -> tokio::task::JoinHandle<ActiveSync>,
) -> Option<CallToolResult> {
    if let Some(result) = callback_status::scope_list(identity, policy, &policy.instance, request) {
        let targets = wait_labels::targets(&result,identity,policy,&policy.instance);
        let base = std::env::var("AGENT_HERDER_PUBLIC_URL").unwrap_or_else(|_| herder::session_link::DEFAULT_PUBLIC_BASE.into());
        let mut labels = wait_labels::registered_labels(&base, &policy.harness, &targets);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(750);
        for (index,(reference,address)) in targets.into_iter().enumerate() {
            let read = tokio::time::timeout_at(deadline,reader.get_session(&address,format!("herder-wait-label-{index}"))).await;
            let Ok(Ok(session)) = read else {break};
            if session.address == address {
                let row = json!({"id":address.native_session_id,"title":session.title,"cwd":session.directory});
                if let Some(label) = labels.get_mut(&reference) {
                    wait_labels::add_metadata(label, wait_labels::metadata_label(&reference, &address.native_session_id, &row));
                }
            }
        }
        return Some(wait_labels::attach(result,&labels));
    }
    let catalog::Request::Sessions(catalog::Sessions::List {
        project_ref,
        node_ref,
        instance_ref,
        cursor,
        scope,
        archived: _,
        parent,
        panel_snapshot,
        ..
    }) = request
    else {
        return None;
    };
    let caller_session = identity.caller_session().or(launcher_session);
    let instance = &policy.instance;
    let result = async move {
        if !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal) {
            return Err("unauthorized");
        }
        if node_ref.as_ref().is_some_and(|value| value != &instance.node.0)
            || instance_ref.as_ref().is_some_and(|value| value != &instance.instance_id)
        {
            return Err("invalid_instance");
        }
        let mut corpus = registered_corpus(identity, policy, instance)?;
        let active = if *panel_snapshot {
            let known = corpus.sessions.iter().map(|(_, address)| address.native_session_id.clone()).collect();
            let sync = refresh(known).await.unwrap_or_default();
            if !sync.active.is_empty() {
                corpus = registered_corpus(identity, policy, instance)?;
            }
            Some(sync)
        } else { None };
        let mut observed = BTreeMap::new();
        if !corpus.sessions.is_empty() {
            let recent = reader.list_recent_sessions("herder-owner-registered-list", None, NATIVE_PAGE.max(corpus.sessions.len()) as u32).await;
            let sessions = match recent {
                Ok(page) => page.sessions,
                Err(_) if active.is_some() => Vec::new(),
                Err(e) if e.0 == "session_list_transport" => return Err("session_list_transport"),
                Err(_) => return Err("source_unavailable"),
            };
            for session in sessions {
                let id = session.address.native_session_id;
                if !corpus.sessions.iter().any(|(_, address)| address.native_session_id == id) {
                    continue;
                }
                let status = match session.time.is_busy() {
                    Some(true) => "running",
                    Some(false) => "idle",
                    None => "unknown",
                };
                let mut row = json!({
                    "id":id, "title":session.title, "harness":policy.harness, "cwd":session.directory, "status":status,
                    "hostId":instance.node.0, "parentThreadId":session.parent_session_id, "needsPermission":session.needs_permission.unwrap_or(false)
                });
                if session.time.updated.is_finite() && session.time.updated >= 0.0
                    && let Some(updated) = chrono::DateTime::from_timestamp_millis(session.time.updated as i64) {
                        row["lastActivity"] = json!(updated.to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
                    }
                if let Some(model) = session.model {
                    row["model"] = json!(model);
                }
                if observed.insert(id, row).is_some() {
                    return Err("ambiguous_native_identity");
                }
            }
        }
        if let Some(active) = &active {
            for (_, address) in &corpus.sessions {
                let id = &address.native_session_id;
                if active.active.contains(id) {
                    observed.entry(id.clone()).or_insert_with(|| json!({"id":id, "title":id}))["status"] = json!("running");
                } else if let Some(row) = observed.get_mut(id)
                    && row["status"] == "running" {
                    row["status"] = json!(if active.complete { "idle" } else { "unknown" });
                }
            }
        }
        let corpus = Corpus {sessions: scope_select(caller_session.filter(|_| parent.is_none() || scope.is_some()), scope.as_deref(), policy, &corpus, &observed)?, truncated: corpus.truncated};
        let corpus = owner_children::by_parent(policy, corpus, &observed, parent.as_deref())?;
        let value = project_registered_listing(identity, caller_session, policy, instance, project_ref.as_deref(), scope.is_some() || caller_session.is_some(), corpus, observed)?;
        let mut value = owner_children::with_parents(policy, value)?;
        if active.as_ref().is_some_and(|snapshot| !snapshot.complete) {
            value["native_coverage_complete"] = json!(false);
        }
        paginate_listing(value, identity, caller_session, instance, request, cursor.as_deref())
    }.await;
    Some(match result {
        Ok(value) => CallToolResult::structured(value),
        Err(code) => error(code),
    })
}
