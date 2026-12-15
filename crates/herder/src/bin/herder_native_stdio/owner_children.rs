//! Reads the parent edges of registered sessions for `session_list` with
//! `parent`, `scope: mine` and `scope: tree`. Decisions live in
//! `attribution::{child_of, with_enrolled_parent}`.
use super::{Corpus, OwnerPolicy, ReadResult, read_store};
use herder::{
    application::{
        claude_web_parent::CloudCompletion,
        scoped_stop::attribution::{AttributionRecord, OwnedAttribution, child_of, with_enrolled_parent},
    },
    mcp::catalog::DeliveryPeer,
};
use rusqlite::{OptionalExtension, params};
use serde_json::Value;
use std::collections::BTreeMap;

pub(super) fn attribution_rows(
    policy: &OwnerPolicy,
    corpus: &Corpus,
    observed: &BTreeMap<String, Value>,
) -> ReadResult<Vec<OwnedAttribution>> {
    let db = read_store(policy)?;
    let mut stmt = db
        .prepare("SELECT value_json FROM settings WHERE scope=?1 AND setting_key='created_by'")
        .map_err(|_| "scope_unavailable")?;
    // A claude.ai parent of a session created before parents were recorded is
    // still named by the callback enrollment of that session.
    let mut enrolled = db
        .prepare("SELECT value_json FROM settings WHERE scope=?1 ORDER BY updated_at LIMIT 1")
        .map_err(|_| "scope_unavailable")?;
    let mut rows = Vec::with_capacity(corpus.sessions.len());
    for (session, address) in &corpus.sessions {
        let scope = serde_json::json!(["attribution", session.0]).to_string();
        let raw: Option<String> = stmt
            .query_row(params![scope], |row| row.get(0))
            .optional()
            .map_err(|_| "scope_unavailable")?;
        let record = match raw.as_deref() {
            Some(raw) => serde_json::from_str::<AttributionRecord>(raw)
                .map_err(|_| "invalid_attribution_store")?,
            None => AttributionRecord::default(),
        };
        let mut record = if record.created_by_session.is_none() && record.parent_session.is_none() {
            let scope = serde_json::json!(["cloud-completion", session.0]).to_string();
            let sender = enrolled
                .query_row(params![scope], |row| row.get::<_, String>(0))
                .optional()
                .map_err(|_| "scope_unavailable")?
                .and_then(|raw| serde_json::from_str::<CloudCompletion>(&raw).ok())
                .map(|callback| callback.sender);
            with_enrolled_parent(record, sender)
        } else {
            record
        };
        let target = DeliveryPeer {
            host_id: policy.instance.node.0.clone(),
            harness: policy.harness.clone(),
            native_session_id: address.native_session_id.clone(),
        };
        if let Some(parent) = observed
            .get(&target.native_session_id)
            .and_then(|m| m["parentThreadId"].as_str())
        {
            record.parent_session = Some(DeliveryPeer {
                native_session_id: parent.into(),
                ..target.clone()
            });
        }
        rows.push(OwnedAttribution {
            session_ref: session.0.clone(),
            target,
            record,
        });
    }
    Ok(rows)
}

/// Keeps the sessions whose creator, recorded parent or native parent thread
/// is `parent`, the native session ID of the asking session.
pub(super) fn by_parent(
    policy: &OwnerPolicy,
    corpus: Corpus,
    observed: &BTreeMap<String, Value>,
    parent: Option<&str>,
) -> ReadResult<Corpus> {
    let Some(parent) = parent else {
        return Ok(corpus);
    };
    let children: Vec<String> = attribution_rows(policy, &corpus, observed)?
        .into_iter()
        .filter(|row| child_of(&row.record, parent))
        .map(|row| row.session_ref)
        .collect();
    Ok(Corpus {
        sessions: corpus
            .sessions
            .into_iter()
            .filter(|(reference, _)| children.contains(&reference.0))
            .collect(),
        truncated: corpus.truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::super::tests::{Fixture, payload};
    use herder::{
        application::scoped_stop::attribution::create_record, mcp::catalog,
        mcp::catalog::DeliveryPeer,
    };
    use rusqlite::{Connection, functions::FunctionFlags, params};
    use serde_json::{Value, json};

    const CLOUD: &str = "session_01Parent";

    fn cloud() -> DeliveryPeer {
        DeliveryPeer {
            host_id: "claude-web".into(),
            harness: "claude".into(),
            native_session_id: CLOUD.into(),
        }
    }

    fn put(f: &Fixture, scope: Value, key: &str, value: String) {
        let db = Connection::open(&f.policy.db).unwrap();
        db.create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8, |_| Ok(3))
            .unwrap();
        db.execute(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES(?1,?2,?3,1,'now')",
            params![scope.to_string(), key, value],
        )
        .unwrap();
    }

    fn children(f: &Fixture) -> Vec<String> {
        let request = catalog::Request::Sessions(catalog::Sessions::List {
            project_ref: None,
            node_ref: None,
            instance_ref: None,
            cursor: None,
            scope: None,
            archived: None,
            parent: Some(CLOUD.into()),
            limit: None,
            status: None,
            panel_snapshot: false,
        });
        let native = |_: &str, _: Value| {
            Ok(json!([{"id":"native-owned"},{"id":"native-new"},{"id":"native-old"}]))
        };
        let result = payload(f.invoke(request, native));
        result["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["session_ref"].as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn a_claude_web_parent_finds_recorded_and_enrolled_children() {
        let f = Fixture::new();
        f.own();
        assert!(children(&f).is_empty());
        // Created now: the parent is recorded at create.
        f.create("alice", "new", &f.policy.instance, "native-new");
        let record = create_record(Some(&cloud()), None, false);
        put(&f, json!(["attribution", "new"]), "created_by", serde_json::to_string(&record).unwrap());
        // Created earlier: only the callback enrollment names the parent.
        f.create("alice", "old", &f.policy.instance, "native-old");
        let enrolled = json!({"sender":cloud(),"turn_id":"turn-1","name":null});
        put(&f, json!(["cloud-completion", "old"]), "turn-1", enrolled.to_string());
        let mut found = children(&f);
        found.sort();
        assert_eq!(found, ["new", "old"]);
    }
}
