//! Upsert compatible message chunks in the existing vector collection.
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

fn point_id(parts: &[&str]) -> String {
    let mut bytes = Sha256::digest(parts.join("\0").as_bytes());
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
pub fn enabled(harness: &str) -> bool {
    let config = settings();
    if config["options"]["enabled"] != true || config["options"]["harnesses"][harness] != true {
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
impl VectorIndex {
    pub async fn index(
        &self,
        scope: &scope::IndexScope,
        doc: &Document<'_>,
        messages: impl IntoIterator<Item = Message>,
    ) -> Result<usize, &'static str> {
        scope.require(doc.harness, doc.source, doc.directory)?;
        if !enabled(doc.harness) {
            return Err("indexing paused");
        }
        let collection = self
            .qdrant(self.qdrant_client.get(&self.collection))
            .send()
            .await
            .map_err(|_| "Qdrant unavailable")?;
        if collection.status() == reqwest::StatusCode::NOT_FOUND {
            let response = self
                .qdrant(self.qdrant_client.put(&self.collection))
                .json(&json!({"vectors":{"size":DIMENSIONS,"distance":"Cosine"}}))
                .send()
                .await
                .map_err(|_| "collection unavailable")?;
            if !response.status().is_success() {
                return Err("collection unavailable");
            }
        } else {
            if !collection.status().is_success() {
                return Err("collection unavailable");
            }
            let info = collection
                .error_for_status()
                .map_err(|_| "collection unavailable")?
                .json::<Value>()
                .await
                .map_err(|_| "invalid collection")?;
            if info["result"]["config"]["params"]["vectors"]["size"] != DIMENSIONS {
                return Err("incompatible collection");
            }
        }
        let mut batch = Vec::new();
        let mut count = 0;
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
                let id = point_id(&[doc.harness, doc.id, &message.id, &chunk.to_string()]);
                batch.push(json!({"id":id,"payload":{"harness":doc.harness,"session_id":doc.id,"message_id":message.id,
                    "role":message.role,"title":doc.title,"directory":doc.directory,"project":doc.directory,"timestamp_ms":message.timestamp_ms,
                    "timestamp":chrono::DateTime::from_timestamp_millis(message.timestamp_ms).map(|d|d.to_rfc3339_opts(chrono::SecondsFormat::Millis,true)),
                    "text":part,"chunk_index":chunk}}));
                chunk += 1;
                if batch.len() == 16 {
                    count += self.flush(doc.harness, &mut batch).await?;
                }
            }
        }
        Ok(count + self.flush(doc.harness, &mut batch).await?)
    }
    async fn flush(&self, harness: &str, batch: &mut Vec<Value>) -> Result<usize, &'static str> {
        if batch.is_empty() {
            return Ok(0);
        }
        if !enabled(harness) {
            return Err("indexing paused");
        }
        let inputs: Vec<_> = batch
            .iter()
            .map(|row| row["payload"]["text"].as_str().unwrap().to_owned())
            .collect();
        let vectors = self
            .embed(&inputs)
            .await
            .map_err(|_| "embeddings unavailable")?;
        if !enabled(harness) {
            return Err("indexing paused");
        }
        for (point, vector) in batch.iter_mut().zip(vectors) {
            point["vector"] = json!(vector);
        }
        let response = self
            .qdrant(
                self.qdrant_client
                    .put(format!("{}/points?wait=true", self.collection)),
            )
            .json(&json!({"points":batch}))
            .send()
            .await
            .map_err(|_| "upsert unavailable")?;
        if !response.status().is_success() {
            return Err("upsert unavailable");
        }
        let count = batch.len();
        batch.clear();
        Ok(count)
    }
}
