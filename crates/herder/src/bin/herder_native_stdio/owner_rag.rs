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
    pub semantic: Option<Vec<rag::Hit>>,
    pub run: Value,
}
impl Stages {
    pub(super) fn fetch(
        input: &IndexedSearch,
        harness: &str,
        ids: Vec<&str>,
    ) -> Result<Self, &'static str> {
        let limit = input.limit.unwrap_or(12);
        if !(1..=20).contains(&limit) || input.query.chars().count() > 1000 {
            return Err("invalid_query");
        }
        let mut must = vec![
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
            Some(vec![])
        } else if settings["options"]["enabled"] != true
            || settings["options"]["harnesses"][harness] != true
        {
            None
        } else {
            std::thread::scope(|scope| {
                scope
                    .spawn(|| {
                        let rt = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()
                            .ok()?;
                        rt.block_on(async {
                            tokio::time::timeout(
                                rag::SEARCH_TIMEOUT,
                                VectorIndex::configured()?.search(&input.query, must, limit),
                            )
                            .await
                            .ok()
                            .flatten()
                        })
                    })
                    .join()
                    .ok()
                    .flatten()
            })
        };
        Ok(Self {
            mode: input.mode,
            limit,
            semantic,
            run: settings["run"].clone(),
        })
    }

    pub(super) fn combine(
        self,
        output: &mut Value,
        allowed: BTreeMap<&str, &str>,
        harness: &str,
        exact_ms: u128,
        semantic_ms: u128,
    ) {
        let mut results = Vec::new();
        if self.mode != SearchMode::Semantic || self.semantic.is_none() {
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
        let available = self.semantic.is_some();
        let mut seen = std::collections::HashSet::new();
        for hit in self.semantic.into_iter().flatten() {
            let mut row = hit.payload;
            let Some(id) = row["session_id"].as_str() else {
                continue;
            };
            let Some(reference) = allowed.get(id) else {
                continue;
            };
            if row["harness"] != harness || !seen.insert(id.to_owned()) {
                continue;
            }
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
        output["run"] = self.run;
        output["hits"] = json!(
            results
                .iter()
                .map(|r| json!({"session_ref":r["session_ref"],"excerpt":r["excerpt"]}))
                .collect::<Vec<_>>()
        );
        output["results"] = json!(results);
    }
}

/// FTS indexes a whole snapshot. With a date filter, verify a matching message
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
    fn outages_use_only_exact_hits_and_semantic_rechecks_acl() {
        let base = json!({"hits":[{"session_ref":"allowed","excerpt":"needle"}],"coverage":"partial","total_hits":1});
        let allowed = BTreeMap::from([("local", "allowed")]);
        let mut exact = base.clone();
        Stages {
            mode: SearchMode::Semantic,
            limit: 2,
            semantic: None,
            run: Value::Null,
        }
        .combine(&mut exact, allowed.clone(), "codex", 1, 2);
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
            semantic: Some(Vec::from(hits)),
            run: Value::Null,
        }
        .combine(&mut semantic, allowed, "codex", 1, 2);
        assert_eq!(semantic["results"].as_array().unwrap().len(), 1);
        assert_eq!(semantic["results"][0]["session_id"], "local");
        assert_eq!(semantic["results"][0]["source"], "semantic");
    }
}
