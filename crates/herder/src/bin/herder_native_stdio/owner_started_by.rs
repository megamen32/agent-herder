//! `startedBy` of a `session_list` row. The projection from what herder
//! stored and what the adapter put in the native row is pure; the decision is
//! `application::started_by`. Only the store read below does I/O.
use herder::{
    application::{
        scoped_stop::attribution::{AttributionRecord, LABEL_CREATE_API, LABEL_WEB_PANEL, LABEL_WORKFLOW},
        started_by::{AgentTrace, PersonSign, StartFacts, started_by},
    },
    mcp::catalog::DeliveryPeer,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

/// Pure: the facts of one session. `created` is the stored create record, if
/// any; `first` the session that sent the first delivery; `native` the row the
/// adapter listed. An adapter states a sign in `meta.startSign`; a parent that
/// is the owner's own project is not an agent's.
pub(crate) fn facts(created: Option<&AttributionRecord>, first: Option<&DeliveryPeer>, native: &Value) -> StartFacts {
    let mut facts = StartFacts::default();
    let sign = native["meta"]["startSign"].as_str().unwrap_or_default();
    if let Some(record) = created {
        if record.created_by_session.is_some() {
            facts.agent.push(AgentTrace::CreatedBySession);
        }
        match record.created_by_label.as_deref() {
            Some(LABEL_WORKFLOW) => facts.agent.push(AgentTrace::Workflow),
            Some(LABEL_CREATE_API) => facts.agent.push(AgentTrace::CreateApi),
            Some(LABEL_WEB_PANEL) => facts.person.push(PersonSign::WebPanel),
            _ => {}
        }
        // Only a create through herder's API stores an opt-out of the callback.
        if record.callback_disabled {
            facts.agent.push(AgentTrace::CreateApi);
        }
        if record.parent_session.is_some() {
            facts.agent.push(AgentTrace::ParentSession);
        }
    }
    if first.is_some() {
        facts.agent.push(AgentTrace::FirstDeliveryFromAgent);
    }
    match sign {
        "dot_task" => facts.agent.push(AgentTrace::DotTask),
        "project_thread" => facts.person.push(PersonSign::ProjectThread),
        "client_chat" => facts.person.push(PersonSign::ClientChat),
        "dot" => facts.person.push(PersonSign::Dot),
        "terminal" => facts.person.push(PersonSign::Terminal),
        _ => {}
    }
    let native_parent = native["parentThreadId"].as_str().is_some_and(|p| !p.is_empty());
    if native_parent && !matches!(sign, "project_thread" | "dot_task") {
        facts.agent.push(AgentTrace::ParentSession);
    }
    facts
}

/// The stored records of one session. A store that cannot be read is no fact:
/// the answer then falls to `unknown`, never to a guess.
pub(crate) fn read(db: &Connection, session_ref: &str, native: &Value) -> Value {
    let scope = json!(["attribution", session_ref]).to_string();
    let record = |key: &str| -> Option<AttributionRecord> {
        let mut stmt = db.prepare_cached("SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2").ok()?;
        let raw: Option<String> = stmt.query_row(params![scope, key], |row| row.get(0)).optional().ok()?;
        serde_json::from_str(&raw?).ok()
    };
    let created = record("created_by");
    let first = record("first_delivered_by").and_then(|r| r.first_delivered_by_session);
    json!(started_by(&facts(created.as_ref(), first.as_ref(), native)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder::application::started_by::By;

    fn peer(id: &str) -> DeliveryPeer {
        DeliveryPeer { host_id: "h".into(), harness: "codex".into(), native_session_id: id.into() }
    }

    fn label(text: &str) -> AttributionRecord {
        AttributionRecord { created_by_label: Some(text.into()), ..Default::default() }
    }

    #[test]
    fn facts_table() {
        let child = AttributionRecord { created_by_session: Some(peer("lead")), parent_session: Some(peer("lead")), ..Default::default() };
        let letter = AttributionRecord { callback_disabled: true, ..Default::default() };
        let empty = AttributionRecord::default();
        for (case, created, first, native, by, reason) in [
            ("hand-out worker", Some(label(LABEL_WORKFLOW)), None, json!({"title":"hand-out · item"}), By::Agent, "workflow"),
            ("child session", Some(child), None, json!({}), By::Agent, "created_by_session"),
            ("letter through the create api", Some(letter), None, json!({}), By::Agent, "create_api"),
            ("native child", None, None, json!({"parentThreadId":"thread-1"}), By::Agent, "parent_session"),
            ("dot task", None, None, json!({"parentThreadId":"dot_1","meta":{"startSign":"dot_task"}}), By::Agent, "dot_task"),
            ("project thread", None, None, json!({"parentThreadId":"chan_1","meta":{"startSign":"project_thread"}}), By::Owner, "project_thread"),
            ("chat opened by hand", Some(empty.clone()), None, json!({"meta":{"startSign":"client_chat"}}), By::Owner, "client_chat"),
            ("agent wrote first to a chat", None, Some(peer("worker")), json!({"meta":{"startSign":"client_chat"}}), By::Agent, "first_delivery_from_agent"),
            ("web panel", Some(label(LABEL_WEB_PANEL)), None, json!({}), By::Owner, "web_panel"),
            ("script through a bare api", Some(empty), None, json!({"title":"Стенд панели"}), By::Unknown, "unknown"),
            ("nothing stored", None, None, json!({}), By::Unknown, "unknown"),
        ] {
            let got = started_by(&facts(created.as_ref(), first.as_ref(), &native));
            assert_eq!((got.by, got.reason), (by, reason), "{case}");
        }
    }
}
