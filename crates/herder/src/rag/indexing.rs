//! Scoped incremental indexing into the versioned vector collection.
use super::*;
use sha2::{Digest, Sha256};
use index_receipt::{Checkpoint, Entry, Pending};
use std::collections::{BTreeMap, BTreeSet};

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
    let mut ids = BTreeSet::new();
    let mut message_ids = BTreeSet::new();
    for message in messages {
        if !matches!(message.role.as_str(), "user" | "assistant") {
            continue;
        }
        if message.id.is_empty() || !message_ids.insert(message.id.clone()) { return Err("RAG source too large or ambiguous"); }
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
fn entry(row: &Value) -> Entry {
    Entry { id: row["id"].as_str().expect("point id").into(),
        hash: fingerprint(std::slice::from_ref(row)) }
}

/// Exact native point receipt. Reject unexpected/duplicate IDs, altered
/// payload, and partial/malformed protocol responses rather than accepting a
/// count as evidence for unrelated points.
fn readback_matches(rows: &[Value], body: &Value, exact_fingerprint: bool) -> Result<BTreeSet<String>, &'static str> {
    let mismatch = "RAG source reconciliation required";
    if body["status"] != "ok" { return Err(mismatch); }
    let returned = body["result"].as_array().ok_or(mismatch)?;
    let expected: BTreeMap<_,_> = rows.iter().map(|r|(r["id"].as_str().expect("point id"),r)).collect();
    let mut found = BTreeSet::new();
    for row in returned {
        let id = row["id"].as_str().ok_or(mismatch)?;
        let wanted = expected.get(id).ok_or(mismatch)?;
        let mut actual = row["payload"].clone();
        let mut requested = wanted["payload"].clone();
        if !exact_fingerprint {
            actual.as_object_mut().ok_or(mismatch)?.remove("source_fingerprint");
            requested.as_object_mut().ok_or(mismatch)?.remove("source_fingerprint");
        }
        if actual != requested || !found.insert(id.to_owned()) { return Err(mismatch); }
    }
    Ok(found)
}

impl VectorIndex {
    pub async fn index(
        &self, permit: &scope::SourcePermit, doc: &Document<'_>,
        messages: impl IntoIterator<Item = Message>,
    ) -> Result<usize, &'static str> {
        self.index_inner(permit,doc,messages,None).await
    }
    pub async fn index_with_budget(
        &self, permit: &scope::SourcePermit, doc: &Document<'_>,
        messages: impl IntoIterator<Item = Message>,
        limiter: &mut super::background::Limiter,
    ) -> Result<usize, &'static str> {
        self.index_inner(permit,doc,messages,Some(limiter)).await
    }
    async fn index_inner(
        &self, permit: &scope::SourcePermit, doc: &Document<'_>,
        messages: impl IntoIterator<Item = Message>,
        mut limiter: Option<&mut super::background::Limiter>,
    ) -> Result<usize, &'static str> {
        permit.require(doc.harness, doc.source, doc.id, doc.directory)?;
        active(permit,doc.harness)?;
        let owner = permit.owner_scope();
        let scope = permit.source_scope();
        let rows = points(doc, &owner, &scope, messages)?;
        let entries: Vec<_> = rows.iter().map(entry).collect();
        let checkpoint = Checkpoint::open(permit.receipts(), &permit.attempt_scope())?;
        let mut state = checkpoint.load(&scope)?;
        state.require_prefix(&entries)?;
        let legacy = checkpoint.legacy()?;
        if legacy.is_none() && state.pending.is_none() && state.committed.len() == entries.len() {
            return Ok(0); // unchanged: no embedding, external reads or writes
        }
        let collection = self.qdrant(self.qdrant_client.get(&self.collection)).send().await
            .map_err(|_| "Qdrant unavailable")?;
        if collection.status() != reqwest::StatusCode::OK {return Err("collection unavailable");}
        let info=collection.json::<Value>().await.map_err(|_|"invalid collection")?;
        if !collection_contract::collection_compatible(200,&info) {return Err("incompatible collection");}
        active(permit,doc.harness)?;
        // Adopt old completed/unknown markers only when current prefix and
        // exact recipient-side readback independently prove all old points.
        if let Some(legacy)=legacy {
            let prefix=rows.get(..legacy.count).ok_or("RAG source reconciliation required")?;
            if fingerprint(prefix)!=legacy.fingerprint {return Err("RAG source reconciliation required");}
            let mut expected=prefix.to_vec();
            for row in &mut expected { row["payload"]["source_fingerprint"]=json!(legacy.fingerprint); }
            let found=self.readback(permit,doc,&expected,true).await?;
            // A completed legacy receipt promises every point; a pending
            // marker only promises the exact attempted identities. A matching
            // subset (including none) is recoverable by the same native
            // idempotent upsert/readback path as a newly pending v2 round.
            // Never adopt unrelated extras or repair a broken completed claim.
            if self.source_count(doc,&owner,&scope,None).await?!=found.len() ||
                (legacy.completed && found.len()!=legacy.count) {
                return Err("RAG source reconciliation required");
            }
            if found.len()==legacy.count {
                state.committed=entries[..legacy.count].to_vec();
            } else {
                state.pending=Some(Pending{entries:entries[..legacy.count].to_vec(),fingerprint:legacy.fingerprint});
            }
            active(permit,doc.harness)?;
            checkpoint.save(&state)?;
        }
        let mut count=self.source_count(doc,&owner,&scope,None).await?;
        // Bootstrap an existing compatible corpus with no local marker only
        // from an exact, contiguous prefix, never merely a nonempty count.
        if state.committed.is_empty() && state.pending.is_none() && count!=0 {
            let found=self.readback(permit,doc,&rows,false).await?;
            if found.len()!=count || rows.get(..count).is_none() ||
                rows[..count].iter().any(|r|!found.contains(r["id"].as_str().unwrap())) {
                return Err("RAG source reconciliation required");
            }
            state.committed=entries[..count].to_vec();
            active(permit,doc.harness)?;
            checkpoint.save(&state)?;
        }
        let mut written=0;
        loop {
            let offset=state.committed.len();
            if offset==rows.len() {
                if count!=offset || state.pending.is_some() {return Err("RAG source reconciliation required");}
                return Ok(written);
            }
            let existing_pending=state.pending.is_some();
            let pending=state.pending.clone().unwrap_or_else(||Pending {
                entries:entries[offset..].to_vec(),fingerprint:fingerprint(&rows[offset..]),
            });
            let end=offset+pending.entries.len();
            let mut expected=rows.get(offset..end).ok_or("RAG source reconciliation required")?.to_vec();
            if fingerprint(&expected)!=pending.fingerprint {return Err("RAG source reconciliation required");}
            for row in &mut expected {row["payload"]["source_fingerprint"]=json!(pending.fingerprint);}
            // Check exact IDs even for first writes: a wrong-scope point with
            // the same ID cannot be hidden behind a zero scoped count.
            // A restart re-applies only authoritatively absent deterministic
            // IDs, never a blind retry of the previous request.
            let found=self.readback(permit,doc,&expected,true).await?;
            if !existing_pending && !found.is_empty() {
                return Err("RAG source reconciliation required");
            }
            if count!=offset+found.len() {return Err("RAG source reconciliation required");}
            let mut missing: Vec<_>=expected.iter().filter(|r|!found.contains(r["id"].as_str().unwrap())).cloned().collect();
            // Validate every embedding batch before any mutation in this round.
            let batch_size=limiter.as_ref().map_or(16,|l|l.batch_size()).clamp(1,16);
            for batch in missing.chunks_mut(batch_size) {
                active(permit,doc.harness)?;
                if let Some(limiter)=limiter.as_deref_mut() {limiter.acquire(doc.harness).await?;}
                active(permit,doc.harness)?;
                let inputs:Vec<_>=batch.iter().map(|r|r["payload"]["text"].as_str().unwrap().to_owned()).collect();
                let vectors=self.embed(&inputs).await.map_err(|_|"embeddings unavailable")?;
                if vectors.len()!=batch.len() {return Err("embeddings unavailable");}
                for (point,vector) in batch.iter_mut().zip(vectors) {point["vector"]=json!(vector);}
            }
            active(permit,doc.harness)?;
            if !existing_pending {
                state.pending=Some(pending.clone());
                checkpoint.save(&state)?;
            }
            if self.source_count(doc,&owner,&scope,None).await?!=count {return Err("RAG source reconciliation required");}
            for batch in missing.chunks(16) {
                active(permit,doc.harness)?;
                let response=self.qdrant(self.qdrant_client.put(format!("{}/points?wait=true",self.collection)))
                    .json(&json!({"points":batch})).send().await.map_err(|_|"upsert outcome unknown; reconciliation required")?;
                let status=response.status().as_u16();
                if !index_receipt::completed_response(status,&response.json::<Value>().await.map_err(|_|"upsert outcome unknown; reconciliation required")?) {
                    return Err("upsert outcome unknown; reconciliation required");
                }
            }
            if self.source_count(doc,&owner,&scope,Some(&pending.fingerprint)).await?!=expected.len() {
                return Err("RAG source reconciliation required");
            }
            // Exact ID/payload readback covers both ACKed and recovered rows.
            if self.readback(permit,doc,&expected,true).await?.len()!=expected.len() ||
                self.source_count(doc,&owner,&scope,None).await?!=end {
                return Err("RAG source reconciliation required");
            }
            active(permit,doc.harness)?;
            state.complete()?;
            checkpoint.save(&state)?;
            written+=missing.len();
            count=end;
        }
    }

    async fn source_count(&self,doc:&Document<'_>,owner:&str,source_scope:&str,
        source_fingerprint:Option<&str>) -> Result<usize,&'static str> {
        let mut filter=source_count_filter(doc.harness,doc.id,source_scope,source_fingerprint);
        filter["filter"]["must"].as_array_mut().unwrap().extend([
            json!({"key":"owner_scope","match":{"value":owner}}),
            json!({"key":"embedding_model","match":{"value":MODEL}}),
            json!({"key":"embedding_dimensions","match":{"value":DIMENSIONS}}),
        ]);
        let response=self.qdrant(self.qdrant_client.post(format!("{}/points/count",self.collection)))
            .json(&filter).send().await.map_err(|_|"RAG source reconciliation required")?;
        let status=response.status().as_u16();
        let body=response.json::<Value>().await.map_err(|_|"RAG source reconciliation required")?;
        index_receipt::count_response(status,&body).ok_or("RAG source reconciliation required")
    }

    async fn readback(&self,permit:&scope::SourcePermit,doc:&Document<'_>,rows:&[Value],exact_fingerprint:bool)
        -> Result<BTreeSet<String>,&'static str> {
        let mut found=BTreeSet::new();
        for batch in rows.chunks(128) {
            active(permit,doc.harness)?;
            let ids:Vec<_>=batch.iter().map(|r|r["id"].clone()).collect();
            let response=self.qdrant(self.qdrant_client.post(format!("{}/points?consistency=all",self.collection)))
                .json(&json!({"ids":ids,"with_payload":true,"with_vector":false}))
                .send().await.map_err(|_|"RAG source reconciliation required")?;
            if response.status()!=reqwest::StatusCode::OK {return Err("RAG source reconciliation required");}
            let body=response.json::<Value>().await.map_err(|_|"RAG source reconciliation required")?;
            found.extend(readback_matches(batch,&body,exact_fingerprint)?);
        }
        Ok(found)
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
    #[test]
    fn stable_message_points_and_exact_remote_readback() {
        let doc=Document{harness:"codex",source:"fixture",id:"session",title:"test",directory:"/fixture"};
        let msg=|id:&str|Message{id:id.into(),role:"user".into(),text:format!("Synthetic sufficiently long message {id}"),timestamp_ms:1};
        let first=points(&doc,"owner","scope",[msg("one")]).unwrap();
        let grown=points(&doc,"owner","scope",[msg("one"),msg("two")]).unwrap();
        assert_eq!(entry(&first[0]),entry(&grown[0]));
        assert_ne!(entry(&grown[0]),entry(&grown[1]));
        assert!(points(&doc,"owner","scope",[msg("one"),msg("one")]).is_err());
        let reply=json!({"status":"ok","result":[grown[0].clone()]});
        let found=readback_matches(&grown,&reply,true).unwrap();
        assert_eq!(found.len(),1);
        let mut bad=reply.clone();
        bad["result"][0]["payload"]["owner_scope"]=json!("foreign");
        assert!(readback_matches(&grown,&bad,true).is_err());
        let duplicate=json!({"status":"ok","result":[grown[0].clone(),grown[0].clone()]});
        assert!(readback_matches(&grown,&duplicate,true).is_err());
        assert!(readback_matches(&grown,&json!({"result":[]}),true).is_err());
    }

}
