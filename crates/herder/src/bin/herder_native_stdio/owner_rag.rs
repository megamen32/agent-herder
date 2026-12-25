//! Adapt the shared vector client to one owner's authorized transcript corpus.
use chrono::NaiveDate;
use herder::{
    mcp::catalog::{IndexedSearch, SearchMode},
    rag::{self, VectorIndex},
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) struct Stages {
    pub mode: SearchMode,
    pub limit: usize,
    pub semantic: Result<Vec<rag::Hit>, String>,
}

/// Why the vector index has nothing to say about this harness, if so.
fn semantic_refusal(options: &Value, harness: &str) -> Option<&'static str> {
    match &options["harnesses"][harness] {
        Value::Null => Some(NOT_INDEXED),
        chosen if options["enabled"] == true && *chosen == true => None,
        _ => Some("semantic search disabled"),
    }
}
/// The harness never had vectors: its exact hits are the whole answer, and the
/// semantic search of the other harnesses still works.
const NOT_INDEXED: &str = "no semantic index for this harness";

impl Stages {
    pub(super) fn fetch(
        input: &IndexedSearch,
        policy: &super::owner_policy::OwnerPolicy,
        ids: Vec<&str>,
    ) -> Result<Self, &'static str> {
        let harness = policy.harness.as_str();
        let owner_scope = rag::scope::owner_scope(&policy.principal.0, &policy.instance, &policy.generation, harness);
        let limit = input.limit.unwrap_or(12);
        if !(1..=20).contains(&limit) || input.query.chars().count() > 1000 {
            return Err("invalid_query");
        }
        let mut must = vec![
            json!({"key":"owner_scope","match":{"value":owner_scope}}),
            json!({"key":"harness","match":{"value":harness}}),
            json!({"key":"session_id","match":{"any":ids}}),
        ];
        if let Some(project) = &input.project {
            must.push(json!({"key":"project","match":{"value":project}}));
        }
        let mut range = serde_json::Map::new();
        for (field, date, offset) in [("gte", &input.from, 0), ("lte", &input.to, 86_399_999)] {
            if let Some(date) = date {
                let day =
                    NaiveDate::parse_from_str(date, "%Y-%m-%d").map_err(|_| "invalid_query")?;
                range.insert(
                    field.into(),
                    json!(
                        day.and_hms_opt(0, 0, 0)
                            .unwrap()
                            .and_utc()
                            .timestamp_millis()
                            + offset
                    ),
                );
            }
        }
        if !range.is_empty() {
            must.push(json!({"key":"timestamp_ms","range":range}));
        }
        let settings = rag::settings();
        let semantic = if input.mode == SearchMode::Exact || ids.is_empty() {
            Ok(vec![])
        } else if let Some(reason) = semantic_refusal(&settings["options"], harness) {
            Err(reason.into())
        } else {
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
                                    .search(&input.query, must, limit),
                            )
                            .await
                            .map_err(|_| "semantic search timeout")?
                        })
                    })
                    .join()
                    .unwrap_or_else(|_| Err("semantic worker unavailable".into()))
            })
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
        for hit in self.semantic.into_iter().flatten() {
            let mut row = hit.payload;
            let Some(id) = row["session_id"].as_str().map(str::to_owned) else {
                continue;
            };
            let Some(reference) = allowed.get(id.as_str()) else {
                continue;
            };
            if row["harness"] != harness || seen.contains(&id) || !verify(&id, &mut row) {
                continue;
            }
            seen.insert(id);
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

/// Read date-filtered excerpts from the same v5 corpus. The legacy fallback is
/// only for snapshots that have not yet been replaced by normalized messages.
pub(super) fn indexed_dated_excerpt(
    connection: &rusqlite::Connection,
    session_ref: &str,
    query: &str,
    from: Option<&str>,
    to: Option<&str>,
) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;

    let midnight = |date: &str, following_day: bool| -> rusqlite::Result<i64> {
        let date = NaiveDate::parse_from_str(date, "%Y-%m-%d")
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        let date = if following_day {
            date.checked_add_days(chrono::Days::new(1))
                .ok_or(rusqlite::Error::InvalidQuery)?
        } else {
            date
        };
        Ok(date
            .and_hms_opt(0, 0, 0)
            .ok_or(rusqlite::Error::InvalidQuery)?
            .and_utc()
            .timestamp_millis())
    };
    let from_ms = from.map(|date| midnight(date, false)).transpose()?;
    let to_ms = to.map(|date| midnight(date, true)).transpose()?;
    if let Some(excerpt) =
        herder::search::messages::dated_excerpt(connection, session_ref, query, from_ms, to_ms)?
    {
        return Ok(Some(excerpt));
    }
    let legacy: Option<String> = connection.query_row(
        "SELECT content FROM session_search_messages WHERE session_ref=?1 AND message_no=0 AND message_id='@legacy'",
        [session_ref], |row| row.get(0),
    ).optional()?;
    Ok(legacy.and_then(|content| dated_excerpt(&content, query, from, to)))
}

/// A legacy FTS snapshot retains its original timestamp-bearing document.
/// in the requested interval before returning its excerpt.
pub(super) fn dated_excerpt(
    content: &str,
    query: &str,
    from: Option<&str>,
    to: Option<&str>,
) -> Option<String> {
    fn visit(row: &Value, query: &str, from: Option<&str>, to: Option<&str>) -> Option<String> {
        if let Some(rows) = row
            .as_array()
            .or_else(|| row["messages"].as_array())
            .or_else(|| row["data"].as_array())
        {
            return rows.iter().find_map(|r| visit(r, query, from, to));
        }
        let p = row.get("payload").unwrap_or(row);
        let info = p.get("info").unwrap_or(p);
        if !matches!(info["role"].as_str(), Some("user" | "assistant")) {
            return None;
        }
        let stamp = row["timestamp"]
            .as_str()
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|d| d.timestamp_millis())
            .or_else(|| info["time"]["created"].as_i64())?;
        let day = chrono::DateTime::from_timestamp_millis(stamp)?
            .date_naive()
            .to_string();
        if from.is_some_and(|start| day.as_str() < start)
            || to.is_some_and(|end| day.as_str() > end)
        {
            return None;
        }
        let parts = p["content"].as_array().or_else(|| p["parts"].as_array());
        let text = parts
            .map(|parts| {
                parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .or_else(|| p["text"].as_str().map(str::to_owned))?;
        text.to_lowercase()
            .contains(query)
            .then(|| rag::scrub(&text).chars().take(1800).collect())
    }
    let query = query.to_lowercase();
    serde_json::Deserializer::from_str(content)
        .into_iter::<Value>()
        .map_while(Result::ok)
        .find_map(|row| visit(&row, &query, from, to))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v5_dated_search_keeps_native_timestamps_and_inclusive_utc_days() {
        use herder::search::messages::{IndexedMessage, upsert_complete_messages};
        use rusqlite::{Connection, functions::FunctionFlags};
        let mut connection = Connection::open_in_memory().unwrap();
        connection
            .create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8,
                |_| Ok(5_i32),
            )
            .unwrap();
        connection.execute_batch("CREATE VIRTUAL TABLE session_search_fts USING fts5(session_ref UNINDEXED, content, tokenize='unicode61'); CREATE TABLE session_search_state(session_ref TEXT PRIMARY KEY NOT NULL, snapshot_id TEXT NOT NULL, content_truncated INTEGER NOT NULL CHECK(content_truncated IN (0,1))) STRICT; PRAGMA user_version=4;").unwrap();
        connection
            .execute_batch(include_str!("../../store/migration_v4_v5.sql"))
            .unwrap();
        let start = NaiveDate::from_ymd_opt(2026, 12, 10)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
            .timestamp_millis();
        let messages = [
            (start - 1, "before"),
            (start + 86_399_999, "inside"),
            (start + 86_400_000, "after"),
        ]
        .into_iter()
        .enumerate()
        .map(|(i, (timestamp_ms, label))| IndexedMessage {
            message_id: format!("m{i}"),
            message_no: (i + 1) as u64,
            role: "user".into(),
            text: format!("needle {label}"),
            is_final: false,
            finished_at: None,
            timestamp_ms: Some(timestamp_ms),
        })
        .collect::<Vec<_>>();
        upsert_complete_messages(&mut connection, "session", &messages).unwrap();
        let excerpt = indexed_dated_excerpt(
            &connection,
            "session",
            "needle",
            Some("2026-12-10"),
            Some("2026-12-10"),
        )
        .unwrap()
        .expect("native timestamp match");
        assert!(excerpt.contains("inside"), "{excerpt}");
        assert!(!excerpt.contains("before") && !excerpt.contains("after"));
        assert!(
            indexed_dated_excerpt(
                &connection,
                "session",
                "needle",
                Some("2026-12-12"),
                Some("2026-12-12"),
            )
            .unwrap()
            .is_none()
        );
        let legacy = json!({"messages":[{"role":"assistant","timestamp":"2026-12-10T12:00:00Z","text":"legacyneedle kept"}]}).to_string();
        connection.execute(
            "INSERT INTO session_search_messages(session_ref,message_id,message_no,role,content,is_final) VALUES(?1,'@legacy',0,'legacy',?2,0)",
            rusqlite::params!["legacy-session", legacy],
        ).unwrap();
        assert!(
            indexed_dated_excerpt(
                &connection,
                "legacy-session",
                "legacyneedle",
                Some("2026-12-10"),
                Some("2026-12-10"),
            )
            .unwrap()
            .unwrap()
            .contains("kept")
        );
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
        let hits = ["revoked", "local", "local"].map(|id| rag::Hit {
            score: 0.9,
            payload: json!({"harness":"codex","session_id":id,"text":"chunk"}),
        });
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
    }

    #[test]
    fn a_harness_without_vectors_is_told_apart_from_an_outage() {
        let options = json!({"enabled":true,"harnesses":{"codex":true,"zcode":false}});
        assert_eq!(semantic_refusal(&options, "codex"), None);
        assert_eq!(semantic_refusal(&options, "zcode"), Some("semantic search disabled"));
        assert_eq!(semantic_refusal(&options, "chatgpt"), Some(NOT_INDEXED));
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
        assert!(scoped_payload(&db, &address, &mut row));
        assert!(!scoped_payload(&db, &address, &mut json!({"session_id":"local","text":"foreign"})));
    }
}
