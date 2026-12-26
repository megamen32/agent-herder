//! Scoped, one-shot indexing into the versioned vector collection.
use super::*;
use sha2::{Digest, Sha256};

pub struct Document<'a> {
    pub harness: &'a str,
    pub source: &'a str,
    pub id: &'a str,
    pub title: &'a str,
    pub directory: &'a str,
}
pub struct Message {
    pub id: String,
    pub role: String,
    pub text: String,
    pub timestamp_ms: i64,
}
const MAX_POINTS: usize = 10_000;

fn point_id(parts: &[&str]) -> String {
    let mut bytes = Sha256::digest(serde_json::to_vec(parts).expect("strings serialize"));
    bytes[6] = (bytes[6] & 15) | 0x50;
    bytes[8] = (bytes[8] & 63) | 0x80;
    let hex: String = bytes[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}
fn fingerprint(points: &[Value]) -> String {
    Sha256::digest(serde_json::to_vec(&(MODEL, DIMENSIONS, points)).expect("payloads serialize"))
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub fn enabled(harness: &str) -> bool {
    let config = settings();
    if !migration_active(&config) || config["options"]["enabled"] != true || config["options"]["harnesses"][harness] != true {
        return false;
    }
    background_enabled()
}
pub(super) fn background_enabled() -> bool {
    match fs::read(path(
        "AGENT_HERDER_INDEXING_SETTINGS",
        ".local/state/agent-herder/indexing-settings.json",
    )) {
        Ok(b) => serde_json::from_slice::<Value>(&b).is_ok_and(|v| v["enabled"] == true),
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}
fn points(
    doc: &Document<'_>,
    owner: &str,
    scope: &str,
    messages: impl IntoIterator<Item = Message>,
) -> Result<Vec<Value>, &'static str> {
    let mut points = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    for message in messages {
        if !matches!(message.role.as_str(), "user" | "assistant") {
            continue;
        }
        let cleaned = scrub(&message.text).replace('\0', " ");
        let units: Vec<_> = cleaned.trim().encode_utf16().collect();
        let mut chunk = 0;
        for start in (0..units.len()).step_by(1620) {
            let s = String::from_utf16_lossy(&units[start..(start + 1800).min(units.len())]);
            let part = s.trim();
            if part.encode_utf16().count() < 20 {
                continue;
            }
            let id = point_id(&[scope, &message.id, &chunk.to_string()]);
            if !ids.insert(id.clone()) || points.len() >= MAX_POINTS {
                return Err("RAG source too large or ambiguous");
            }
            points.push(json!({"id":id,"payload":{"owner_scope":owner,"source_scope":scope,
                "embedding_model":MODEL,"embedding_dimensions":DIMENSIONS,"harness":doc.harness,"session_id":doc.id,"message_id":message.id,
                "role":message.role,"title":doc.title,"directory":doc.directory,"project":doc.directory,"timestamp_ms":message.timestamp_ms,
                "timestamp":chrono::DateTime::from_timestamp_millis(message.timestamp_ms).map(|d|d.to_rfc3339_opts(chrono::SecondsFormat::Millis,true)),
                "text":part,"chunk_index":chunk}}));
            chunk += 1;
        }
    }
    Ok(points)
}
fn active(permit: &scope::SourcePermit, harness: &str) -> Result<(), &'static str> {
    if !enabled(harness) {
        return Err("indexing paused");
    }
    permit.recheck()
}
/// Pure count filter (functional core): identity in, filter out. Counts belong
/// to the owning source: unrelated sources sharing a session id must not
/// collide, while fingerprint keeps the per-source replay protection exact.
fn source_count_filter(
    harness: &str,
    session_id: &str,
    source_scope: &str,
    source_fingerprint: Option<&str>,
) -> Value {
    let mut must = vec![
        json!({"key":"harness","match":{"value":harness}}),
        json!({"key":"session_id","match":{"value":session_id}}),
        json!({"key":"source_scope","match":{"value":source_scope}}),
    ];
    if let Some(fingerprint) = source_fingerprint {
        must.push(json!({"key":"source_fingerprint","match":{"value":fingerprint}}));
    }
    json!({"filter":{"must":must},"exact":true})
}
impl VectorIndex {
    pub async fn index(
        &self,
        permit: &scope::SourcePermit,
        doc: &Document<'_>,
        messages: impl IntoIterator<Item = Message>,
    ) -> Result<usize, &'static str> {
        permit.require(doc.harness, doc.source, doc.id, doc.directory)?;
        if !enabled(doc.harness) {
            return Err("indexing paused");
        }
        let owner = permit.owner_scope();
        let scope = permit.source_scope();
        let attempt_scope = permit.attempt_scope();
        index_receipt::Attempt::require_unattempted(permit.receipts(), &attempt_scope)?;
        let mut rows = points(doc, &owner, &scope, messages)?;
        if rows.is_empty() {
            return Ok(0);
        }
        let fingerprint = fingerprint(&rows);
        for row in &mut rows {
            row["payload"]["source_fingerprint"] = json!(fingerprint);
        }
        let collection = self
            .qdrant(self.qdrant_client.get(&self.collection))
            .send()
            .await
            .map_err(|_| "Qdrant unavailable")?;
        if collection.status() != reqwest::StatusCode::OK {
            return Err("collection unavailable");
        }
        let info = collection
            .json::<Value>()
            .await
            .map_err(|_| "invalid collection")?;
        if !collection_contract::collection_compatible(200, &info) {
            return Err("incompatible collection");
        }
        // No collection creation, destructive replacement or blind restart:
        // the owner must provision the verified collection before activation.
        self.require_source_count(doc, &scope, None, 0).await?;
        // Validate ALL embedding batches before any mutation. A mismatched or
        // missing model in a later batch must not partially index this source.
        for batch in rows.chunks_mut(16) {
            active(permit, doc.harness)?;
            let inputs: Vec<_> = batch
                .iter()
                .map(|row| row["payload"]["text"].as_str().unwrap().to_owned())
                .collect();
            let vectors = self
                .embed(&inputs)
                .await
                .map_err(|_| "embeddings unavailable")?;
            for (point, vector) in batch.iter_mut().zip(vectors) {
                point["vector"] = json!(vector);
            }
        }
        active(permit, doc.harness)?;
        let count = rows.len();
        // Durable prior marker blocks restart/replacement even if a write reply
        // is lost before the target shows points. The operator must reconcile it.
        let attempt =
            index_receipt::Attempt::begin(permit.receipts(), &attempt_scope, &fingerprint, count)?;
        self.require_source_count(doc, &scope, None, 0).await?;
        for batch in rows.chunks(16) {
            active(permit, doc.harness)?;
            let response = self
                .qdrant(
                    self.qdrant_client
                        .put(format!("{}/points?wait=true", self.collection)),
                )
                .json(&json!({"points":batch}))
                .send()
                .await
                .map_err(|_| "upsert outcome unknown; reconciliation required")?;
            let status = response.status().as_u16();
            if !index_receipt::completed_response(
                status,
                &response
                    .json::<Value>()
                    .await
                    .map_err(|_| "upsert outcome unknown; reconciliation required")?,
            ) {
                return Err("upsert outcome unknown; reconciliation required");
            }
        }
        self.require_source_count(doc, &scope, Some(&fingerprint), count)
            .await?;
        attempt.complete(count)?;
        Ok(count)
    }
async fn require_source_count(
        &self,
        doc: &Document<'_>,
        source_scope: &str,
        source_fingerprint: Option<&str>,
        expected: usize,
    ) -> Result<(), &'static str> {
        let filter = source_count_filter(doc.harness, doc.id, source_scope, source_fingerprint);
        let response = self
            .qdrant(
                self.qdrant_client
                    .post(format!("{}/points/count", self.collection)),
            )
            .json(&filter)
            .send()
            .await
            .map_err(|_| "RAG source reconciliation required")?;
        let status = response.status().as_u16();
        let body = response
            .json::<Value>()
            .await
            .map_err(|_| "RAG source reconciliation required")?;
        if !index_receipt::count_response(status, &body, expected) {
            return Err("RAG source reconciliation required");
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn source_count_filter_scopes_counts_to_the_owning_source() {
        let filter = source_count_filter("codex", "same", "owner-a/sessions_v1", None);
        let must = filter["filter"]["must"].as_array().unwrap();
        assert!(must.contains(&json!({"key":"source_scope","match":{"value":"owner-a/sessions_v1"}})));
        assert!(!serde_json::to_string(&filter).unwrap().contains("source_fingerprint"));
        // Two authorized sources sharing a native session id never share a count filter.
        let other = source_count_filter("codex", "same", "owner-b/sessions_v1", None);
        assert_ne!(filter, other);
        let scoped = source_count_filter("codex", "same", "owner-a/sessions_v1", Some("fp1"));
        let must = scoped["filter"]["must"].as_array().unwrap();
        assert!(must.contains(&json!({"key":"source_fingerprint","match":{"value":"fp1"}})));
    }
    #[test]
    fn source_address_and_fingerprint_separate_equal_native_ids_and_changed_contents() {
        let doc = Document {
            harness: "fixture",
            source: "fixture-source",
            id: "same",
            title: "fixture",
            directory: "/fixture",
        };
        let message = |text: &str| Message {
            id: "same-message".into(),
            role: "user".into(),
            text: text.into(),
            timestamp_ms: 1,
        };
        let a = points(
            &doc,
            "owner-a",
            "scope-a",
            [message("Synthetic content long enough for a chunk")],
        )
        .unwrap();
        let b = points(
            &doc,
            "owner-b",
            "scope-b",
            [message("Synthetic content long enough for a chunk")],
        )
        .unwrap();
        let changed = points(
            &doc,
            "owner-a",
            "scope-a",
            [message("Different synthetic content for a chunk")],
        )
        .unwrap();
        assert_ne!(a[0]["id"], b[0]["id"]);
        assert_ne!(fingerprint(&a), fingerprint(&changed));
    }
}
