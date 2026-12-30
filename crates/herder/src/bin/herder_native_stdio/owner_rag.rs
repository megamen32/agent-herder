//! Adapt the shared vector client to one owner's authorized transcript corpus.
use herder::{
    mcp::catalog::{IndexedSearch, SearchMode},
    rag::{self, VectorIndex},
    search::history::Window,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) struct Stages {
    pub mode: SearchMode,
    pub limit: usize,
    pub semantic: Result<Vec<rag::Hit>, String>,
}

/// Characters of one question.
pub(super) const QUERY_LIMIT: usize = 1024;

/// Why the vector index has nothing to say about this harness, if so.
fn semantic_refusal(options: &Value, harness: &str) -> Option<&'static str> {
    if !rag::scope::supports_semantic(harness) {
        Some(NOT_INDEXED)
    } else if rag::scope::switched_on(options, harness) {
        None
    } else {
        Some("semantic search disabled")
    }
}
/// The harness never had vectors: its exact hits are the whole answer, and the
/// semantic search of the other harnesses still works.
const NOT_INDEXED: &str = "no semantic index for this harness";

fn scoped_filter(
    owner_scope: &str,
    harness: &str,
    ids: &[&str],
    project: Option<&str>,
    window: Option<Window>,
) -> Vec<Value> {
    let mut must = vec![
        json!({"key":"owner_scope","match":{"value":owner_scope}}),
        json!({"key":"harness","match":{"value":harness}}),
        json!({"key":"session_id","match":{"any":ids}}),
        json!({"key":"embedding_model","match":{"value":rag::MODEL}}),
        json!({"key":"embedding_dimensions","match":{"value":rag::DIMENSIONS}}),
    ];
    if let Some(project) = project {
        must.push(json!({"key":"project","match":{"value":project}}));
    }
    if let Some(window) = window {
        must.push(json!({"key":"timestamp_ms","range":{"gte":window.from_ms,"lt":window.to_ms}}));
    }
    must
}

fn matching_owner(hits: Vec<rag::Hit>, owner_scope: &str) -> Vec<rag::Hit> {
    hits.into_iter()
        .filter(|hit| hit.payload["owner_scope"].as_str() == Some(owner_scope)
            && rag::payload_matches_embedding(&hit.payload))
        .collect()
}

impl Stages {
    pub(super) const MAX_LIMIT: usize = 20;

    pub(super) fn fetch(
        input: &IndexedSearch,
        policy: &super::owner_policy::OwnerPolicy,
        ids: Vec<&str>,
        window: Option<Window>,
        limit: usize,
    ) -> Result<Self, &'static str> {
        let harness = policy.harness.as_str();
        let owner_scope = rag::scope::owner_scope(
            &policy.principal.0,
            &policy.instance,
            &policy.generation,
            harness,
        );
        Self::fetch_with(input, &owner_scope, harness, ids, window, limit, &rag::settings(), |query, must, limit| {
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .map_err(|_| "semantic worker unavailable")?;
                        rt.block_on(async {
                            tokio::time::timeout(
                                rag::SEARCH_TIMEOUT,
                                VectorIndex::configured()
                                    .ok_or("embedding settings unavailable")?
                                    .search(query, must, limit),
                            )
                            .await
                            .map_err(|_| "semantic search timeout")?
                        })
                    })
                    .join()
                    .unwrap_or_else(|_| Err("semantic worker unavailable".into()))
            })
        })
    }

    // One actual query boundary; tests supply a deterministic fake model/vector
    // reply, never configure the production client or use the network.
    pub(super) fn fetch_with(
        input: &IndexedSearch,
        owner_scope: &str,
        harness: &str,
        ids: Vec<&str>,
        window: Option<Window>,
        limit: usize,
        settings: &Value,
        search: impl FnOnce(&str, Vec<Value>, usize) -> Result<Vec<rag::Hit>, String>,
    ) -> Result<Self, &'static str> {
        if !(1..=Self::MAX_LIMIT).contains(&limit) {
            return Err("invalid_limit");
        }
        if input.query.chars().count() > QUERY_LIMIT {
            return Err("search_query_limit_exceeded");
        }
        let must = scoped_filter(
            owner_scope,
            harness,
            &ids,
            input.project.as_deref(),
            window,
        );
        let semantic = if input.mode == SearchMode::Exact || ids.is_empty() {
            Ok(vec![])
        } else if !rag::migration_active(settings) {
            Err("Qwen migration not activated".into())
        } else if let Some(reason) = semantic_refusal(&settings["options"], harness) {
            Err(reason.into())
        } else {
            search(&input.query, must, limit)
            .map(|hits| matching_owner(hits, owner_scope))
        };
        Ok(Self {
            mode: input.mode,
            limit,
            semantic,
        })
    }

    pub(super) fn combine(
        self,
        output: &mut Value,
        allowed: BTreeMap<&str, &str>,
        harness: &str,
        exact_ms: u128,
        semantic_ms: u128,
        verify: impl Fn(&str, &mut Value) -> bool,
    ) {
        let mut results = Vec::new();
        if self.mode != SearchMode::Semantic || self.semantic.is_err() {
            for hit in output["hits"]
                .as_array()
                .into_iter()
                .flatten()
                .take(self.limit)
            {
                if let Some((id, _)) = allowed
                    .iter()
                    .find(|(_, reference)| hit["session_ref"] == ***reference)
                {
                    results.push(json!({"session_id":id,"harness":harness,"session_ref":hit["session_ref"],"excerpt":hit["excerpt"],"text":hit["excerpt"],"source":"exact","score":1}));
                }
            }
        }
        let available = self.semantic.is_ok();
        let not_indexed = self.semantic.as_ref().is_err_and(|reason| reason == NOT_INDEXED);
        if let Err(reason) = &self.semantic {
            output["searchError"] = json!(reason);
        }
        let mut seen = std::collections::HashSet::new();
        // The same text copied into many sessions counts once.
        let mut texts = std::collections::HashSet::new();
        for hit in self.semantic.into_iter().flatten() {
            let mut row = hit.payload;
            let Some(id) = row["session_id"].as_str().map(str::to_owned) else {
                continue;
            };
            let Some(reference) = allowed.get(id.as_str()) else {
                continue;
            };
            if row["harness"] != harness || !rag::payload_matches_embedding(&row)
                || seen.contains(&id) || texts.contains(&same_text(&row)) || !verify(&id, &mut row) {
                continue;
            }
            seen.insert(id);
            texts.insert(same_text(&row));
            row["session_ref"] = json!(reference);
            row["source"] = json!("semantic");
            row["score"] = json!(hit.score);
            row["excerpt"] = row["text"].clone();
            results.push(row);
            if seen.len() == self.limit {
                break;
            }
        }
        if self.mode != SearchMode::Exact {
            output["semantic"] = json!(if available {
                "available"
            } else if not_indexed {
                "not_indexed"
            } else {
                "unavailable"
            });
        }
        if self.mode != SearchMode::Exact && available {
            output["complete"] = json!(false);
            output["coverage"] = json!("partial");
            output["total_hits"] = json!(results.len());
        }
        output["mode"] = json!(self.mode);
        output["timings"] =
            json!({"exactMs":exact_ms,"semanticMs":semantic_ms,"totalMs":exact_ms+semantic_ms});
        output["hits"] = json!(
            results
                .iter()
                .map(|r| json!({"session_ref":r["session_ref"],"excerpt":r["excerpt"]}))
                .collect::<Vec<_>>()
        );
        output["results"] = json!(results);
    }
}

/// Pure: a hit's text with spacing and letter case set aside.
fn same_text(row: &Value) -> String {
    row["text"].as_str().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// The texts the index holds for a session: one document in v4, a row per message in v5.
fn session_contents(db: &rusqlite::Connection, key: &str) -> rusqlite::Result<Vec<String>> {
    let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let table = if version == 5 { "session_search_messages" } else { "session_search_fts" };
    db.prepare(&format!("SELECT content FROM {table} WHERE session_ref=?1"))?
        .query_map([key], |r| r.get(0))?
        .collect()
}

/// TS points have no owner/node field. Project text only when it occurs in
/// this exact registered address's snapshot, including JSON-escaped strings.
pub(super) fn scoped_payload(
    db: &rusqlite::Connection,
    session: &herder::domain::address::SessionRef,
    address: &herder::domain::address::SessionAddress,
    policy: &super::owner_policy::OwnerPolicy,
    row: &mut Value,
) -> bool {
    // Current native project is read only through the existing checked owner
    // profile, never inferred from the vector project/directory labels.
    let owner=rag::scope::SemanticOwner{
        profile:policy.semantic_profile.as_deref(),principal:&policy.principal.0,
        generation:&policy.generation,harness:&policy.harness,db:&policy.db,gate:&policy.gate,
    };
    if !row["project"].as_str().is_some_and(|project|
        rag::scope::semantic_project_allowed(db, session, address, &owner, project, &rag::settings()["options"])) {
        return false;
    }
    current_text(db, address, row)
}

pub(super) fn current_text(
    db: &rusqlite::Connection,
    address: &herder::domain::address::SessionAddress,
    row: &mut Value,
) -> bool {
    let Ok(key) = serde_json::to_string(address) else {
        return false;
    };
    session_contents(db, &key).is_ok_and(|contents| scope_payload(&contents, row))
}

/// Pure: keeps a hit whose text is in one of the session's own texts, and blanks
/// the labels that are not.
fn scope_payload(contents: &[String], row: &mut Value) -> bool {
    let present = |text: &str| {
        let encoded = json!(text).to_string();
        !text.is_empty()
            && contents.iter().any(|content| {
                content.contains(text) || content.contains(&encoded[1..encoded.len() - 1])
            })
    };
    if !row["text"].as_str().is_some_and(present) {
        return false;
    }
    for key in ["title", "directory", "project"] {
        if !row[key].as_str().is_some_and(present) {
            row[key] = if key == "title" {
                row["session_id"].clone()
            } else {
                json!("")
            };
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn owner_filter_preserves_main_date_range_and_rejects_foreign_or_legacy_hits() {
        let filter = scoped_filter(
            "owner-a",
            "fixture",
            &["native"],
            Some("project"),
            Some(Window {
                from_ms: 10,
                to_ms: 20,
            }),
        );
        assert_eq!(
            filter,
            vec![
                json!({"key":"owner_scope","match":{"value":"owner-a"}}),
                json!({"key":"harness","match":{"value":"fixture"}}),
                json!({"key":"session_id","match":{"any":["native"]}}),
                json!({"key":"embedding_model","match":{"value":"qwen3-embedding-fast-1024-v1"}}),
                json!({"key":"embedding_dimensions","match":{"value":1024}}),
                json!({"key":"project","match":{"value":"project"}}),
                json!({"key":"timestamp_ms","range":{"gte":10,"lt":20}}),
            ]
        );
        let hits = [
            json!({"owner_scope":"owner-a","embedding_model":"qwen3-embedding-fast-1024-v1","embedding_dimensions":1024}),
            json!({"owner_scope":"owner-b","embedding_model":"qwen3-embedding-fast-1024-v1","embedding_dimensions":1024}),
            json!({"owner_scope":"owner-a","embedding_model":"different-1024","embedding_dimensions":1024}),
            json!({"owner_scope":"owner-a","embedding_dimensions":1024}),
            json!({"owner_scope":"owner-a","embedding_model":"qwen3-embedding-fast-1024-v1"}),
            json!({"owner_scope":"owner-a","embedding_model":"qwen3-embedding-fast-1024-v1","embedding_dimensions":3840}),
            json!({}),
        ]
        .into_iter()
        .map(|payload| rag::Hit {
            score: 0.9,
            payload,
        })
        .collect();
        let scoped = matching_owner(hits, "owner-a");
        assert_eq!(scoped.len(), 1);
        assert_eq!(scoped[0].payload["owner_scope"], "owner-a");
    }
    #[test]
    fn outages_use_only_exact_hits_and_semantic_rechecks_acl() {
        let base = json!({"hits":[{"session_ref":"allowed","excerpt":"needle"}],"coverage":"partial","total_hits":1});
        let allowed = BTreeMap::from([("local", "allowed")]);
        let mut exact = base.clone();
        Stages {
            mode: SearchMode::Semantic,
            limit: 2,
            semantic: Err("Qdrant unreachable".into()),
        }
        .combine(&mut exact, allowed.clone(), "codex", 1, 2, |_, _| true);
        assert_eq!(exact["semantic"], "unavailable");
        assert_eq!(exact["hits"], base["hits"]);
        let hits = [
            json!({"harness":"codex","session_id":"local","text":"wrong model","embedding_model":"different-1024","embedding_dimensions":1024}),
            json!({"harness":"codex","session_id":"local","text":"missing model","embedding_dimensions":1024}),
            json!({"harness":"codex","session_id":"revoked","text":"chunk","embedding_model":"qwen3-embedding-fast-1024-v1","embedding_dimensions":1024}),
            json!({"harness":"codex","session_id":"local","text":"chunk","embedding_model":"qwen3-embedding-fast-1024-v1","embedding_dimensions":1024}),
            json!({"harness":"codex","session_id":"local","text":"chunk","embedding_model":"qwen3-embedding-fast-1024-v1","embedding_dimensions":1024}),
        ].map(|payload|rag::Hit {score:0.9,payload});
        let mut semantic = base;
        Stages {
            mode: SearchMode::Semantic,
            limit: 2,
            semantic: Ok(Vec::from(hits)),
        }
        .combine(&mut semantic, allowed, "codex", 1, 2, |_, _| true);
        assert_eq!(semantic["results"].as_array().unwrap().len(), 1);
        assert_eq!(semantic["results"][0]["session_id"], "local");
        assert_eq!(semantic["results"][0]["source"], "semantic");
        assert_eq!(semantic["results"][0]["text"], "chunk");
    }

    #[test]
    fn one_text_copied_into_many_sessions_is_one_hit() {
        let hit = |id: &str, text: &str| rag::Hit { score: 0.9, payload: json!({"harness":"codex","session_id":id,"text":text,
            "embedding_model":rag::MODEL,"embedding_dimensions":rag::DIMENSIONS}) };
        let mut output = json!({"hits":[]});
        Stages { mode: SearchMode::Semantic, limit: 5, semantic: Ok(vec![hit("a", "Same  rules"), hit("b", "same rules"), hit("c", "other")]) }
            .combine(&mut output, BTreeMap::from([("a", "ra"), ("b", "rb"), ("c", "rc")]), "codex", 1, 2, |_, _| true);
        let found: Vec<_> = output["results"].as_array().unwrap().iter().map(|r| r["session_id"].as_str().unwrap()).collect();
        assert_eq!(found, ["a", "c"]);
    }

    #[test]
    fn a_harness_without_vectors_is_told_apart_from_an_outage() {
        let options = json!({"enabled":true,"harnesses":{"codex":true,"zcode":false}});
        assert_eq!(semantic_refusal(&options, "codex"), None);
        assert_eq!(semantic_refusal(&options, "zcode"), Some("semantic search disabled"));
        assert_eq!(semantic_refusal(&options, "chatgpt"), None);
        assert_eq!(semantic_refusal(&options, "qoder"), Some(NOT_INDEXED));
        let off = json!({"enabled":false,"harnesses":{"codex":true}});
        assert_eq!(semantic_refusal(&off, "codex"), Some("semantic search disabled"));

        let mut output = json!({"hits":[{"session_ref":"allowed","excerpt":"needle"}],"coverage":"partial","total_hits":1});
        Stages { mode: SearchMode::Hybrid, limit: 2, semantic: Err(NOT_INDEXED.into()) }
            .combine(&mut output, BTreeMap::from([("local", "allowed")]), "chatgpt", 1, 2, |_, _| true);
        assert_eq!(output["semantic"], "not_indexed");
        assert_eq!(output["results"][0]["session_id"], "local");
    }

    #[test]
    fn a_payload_keeps_only_what_the_session_texts_contain() {
        let texts = ["first \"quoted\"".to_owned(), "second in /own/dir".to_owned()];
        let mut row = json!({"session_id":"local","text":"second","title":"foreign","directory":"/own/dir","project":"/foreign"});
        assert!(scope_payload(&texts, &mut row));
        assert_eq!(row, json!({"session_id":"local","text":"second","title":"local","directory":"/own/dir","project":""}));
        assert!(!scope_payload(&texts, &mut json!({"session_id":"local","text":"foreign"})));
        assert!(!scope_payload(&texts, &mut json!({"session_id":"local","text":""})));
        let json_text = [r#"{"text":"a \"b\""}"#.to_owned()];
        assert!(scope_payload(&json_text, &mut json!({"session_id":"local","text":"a \"b\""})));
    }

    #[test]
    fn a_semantic_hit_in_any_message_of_a_v5_session_is_kept() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE session_search_messages(session_ref TEXT, content TEXT); PRAGMA user_version=5;").unwrap();
        let address: herder::domain::address::SessionAddress = serde_json::from_value(
            json!({"instance":{"node":"n","instance_id":"i"},"native_session_id":"local"}),
        ).unwrap();
        let key = serde_json::to_string(&address).unwrap();
        for text in ["the first message", "the second message"] {
            db.execute("INSERT INTO session_search_messages VALUES(?1,?2)", [key.as_str(), text]).unwrap();
        }
        let mut row = json!({"session_id":"local","text":"the second message"});
        assert!(current_text(&db, &address, &mut row));
        assert!(!current_text(&db, &address, &mut json!({"session_id":"local","text":"foreign"})));
    }
}
