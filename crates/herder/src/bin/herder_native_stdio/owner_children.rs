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

/// The stored attribution of one session. A session with no recorded creator
/// or parent is watched by the claude.ai chat that enrolled for its callback
/// (a create before parents were recorded, or `session_register`); that chat
/// is the parent it reports to.
struct Records<'db> {
    created: rusqlite::Statement<'db>,
    enrolled: rusqlite::Statement<'db>,
}

impl<'db> Records<'db> {
    fn new(db: &'db rusqlite::Connection) -> ReadResult<Self> {
        let prepare = |sql| db.prepare(sql).map_err(|_| "scope_unavailable");
        Ok(Self {
            created: prepare("SELECT value_json FROM settings WHERE scope=?1 AND setting_key='created_by'")?,
            enrolled: prepare("SELECT value_json FROM settings WHERE scope=?1 ORDER BY updated_at LIMIT 1")?,
        })
    }

    fn read(&mut self, session_ref: &str) -> ReadResult<AttributionRecord> {
        let scope = serde_json::json!(["attribution", session_ref]).to_string();
        let raw: Option<String> = self
            .created
            .query_row(params![scope], |row| row.get(0))
            .optional()
            .map_err(|_| "scope_unavailable")?;
        let record = match raw.as_deref() {
            Some(raw) => serde_json::from_str::<AttributionRecord>(raw)
                .map_err(|_| "invalid_attribution_store")?,
            None => AttributionRecord::default(),
        };
        if record.created_by_session.is_some() || record.parent_session.is_some() {
            return Ok(record);
        }
        let scope = serde_json::json!(["cloud-completion", session_ref]).to_string();
        let sender = self
            .enrolled
            .query_row(params![scope], |row| row.get::<_, String>(0))
            .optional()
            .map_err(|_| "scope_unavailable")?
            .and_then(|raw| serde_json::from_str::<CloudCompletion>(&raw).ok())
            .map(|callback| callback.sender);
        Ok(with_enrolled_parent(record, sender))
    }
}

pub(super) fn attribution_rows(
    policy: &OwnerPolicy,
    corpus: &Corpus,
    observed: &BTreeMap<String, Value>,
) -> ReadResult<Vec<OwnedAttribution>> {
    let db = read_store(policy)?;
    let mut records = Records::new(&db)?;
    let mut rows = Vec::with_capacity(corpus.sessions.len());
    for (session, address) in &corpus.sessions {
        let mut record = records.read(&session.0)?;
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

/// Names the recorded parent of every listed session that has no native
/// parent thread, so the web panel can show children under their parent.
/// Enrichment only: a store or record that cannot be read leaves the row as it is.
pub(super) fn with_parents(policy: &OwnerPolicy, mut value: Value) -> ReadResult<Value> {
    let Some(rows) = value["sessions"].as_array_mut() else {
        return Ok(value);
    };
    let Ok(db) = read_store(policy) else { return Ok(value) };
    let Ok(mut records) = Records::new(&db) else { return Ok(value) };
    for row in rows.iter_mut().filter(|row| row["parent"].is_null()) {
        let Some(reference) = row["session_ref"].as_str() else { continue };
        let Ok(record) = records.read(reference) else { continue };
        if let Some(parent) = record.created_by_session.or(record.parent_session)
            && let Ok(parent) = serde_json::to_value(parent)
        {
            row["parentSession"] = parent;
        }
    }
    Ok(value)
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
            panel_snapshot: false, main_session_recent: false, cost_days: None,
        });
        let native = |_: &str, _: Value| {
            Ok(json!([{"id":"native-owned"},{"id":"native-new"},{"id":"native-old"}]))
        };
        let result = payload(f.invoke(request, native));
        let rows = result["sessions"].as_array().unwrap();
        // Each child also names its parent for the web panel.
        assert!(rows.iter().all(|row| row["parentSession"]["nativeSessionId"] == CLOUD), "{result}");
        rows.iter().map(|row| row["session_ref"].as_str().unwrap().to_owned()).collect()
    }

    #[test]
    fn a_claude_web_parent_finds_recorded_and_enrolled_children() {
        let f = Fixture::new();
        f.own();
        assert!(children(&f).is_empty());
        // Created now: the parent is recorded at create.
        f.create("alice", "new", &f.policy.instance, "native-new");
        let record = create_record(None, Some(&cloud()), None, false);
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
