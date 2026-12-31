//! Scoped incremental indexing into the versioned vector collection.
use super::*;
use sha2::{Digest, Sha256};
use index_receipt::{Checkpoint, Points, valid_intermediate};
use std::collections::BTreeSet;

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
    if !migration_active(&config) || !scope::supports_semantic(harness) || !scope::switched_on(&config["options"], harness) {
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
        if !matches!(message.role.as_str(), "user" | "assistant" | "legacy") {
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
// Resolving an old indeterminate batch is progress, but when the latest
// prepared snapshot contains a newer edit, it is not current coverage yet.
fn completed_attempt(prepared: bool, target: &Points, desired: &Points, count: usize) -> Result<usize, &'static str> {
    if prepared && target != desired { return Err("RAG latest revision pending"); }
    Ok(count)
}

fn active(permit: &scope::SourcePermit, harness: &str) -> Result<(), &'static str> {
    if !enabled(harness) {
        return Err("indexing paused");
    }
    permit.recheck()
}
const RECONCILE:&str="RAG source reconciliation required";

fn point_entries(rows:&[Value])->Points {
    rows.iter().map(|row|(row["id"].as_str().expect("point id").to_owned(),
        fingerprint(std::slice::from_ref(row)))).collect()
}
fn source_count_filter(doc:&Document<'_>,owner:&str,scope:&str)->Value {
    json!({"filter":{"must":[
        {"key":"harness","match":{"value":doc.harness}},
        {"key":"session_id","match":{"value":doc.id}},
        {"key":"source_scope","match":{"value":scope}},
        {"key":"owner_scope","match":{"value":owner}},
        {"key":"embedding_model","match":{"value":MODEL}},
        {"key":"embedding_dimensions","match":{"value":DIMENSIONS}},
    ]},"exact":true})
}
fn known_ids(a:&Points,b:&Points,c:&Points)->BTreeSet<String> {
    a.keys().chain(b.keys()).chain(c.keys()).cloned().collect()
}
fn batch_ids(old:&Points,target:&Points)->Option<(BTreeSet<String>,bool)> {
    let ids:BTreeSet<_>=old.keys().chain(target.keys()).filter(|id|old.get(*id)!=target.get(*id)).cloned().collect();
    let delete=!target.contains_key(ids.first()?);
    (ids.len()<=16&&ids.iter().all(|id|target.contains_key(id)!=delete)).then_some((ids,delete))
}
/// Recipient projection retains only exact ID/payload hashes; no transcript
/// content, broad delete filter or inferred identity enters the receipt.
fn readback_points(ids:&[String],body:&Value)->Result<Points,&'static str> {
    if body["status"]!="ok" {return Err(RECONCILE);}
    let mut found=Points::new();
    for row in body["result"].as_array().ok_or(RECONCILE)? {
        let id=row["id"].as_str().ok_or(RECONCILE)?;
        if !ids.iter().any(|value|value==id)||!row["payload"].is_object() {return Err(RECONCILE);}
        let exact=json!({"id":id,"payload":row["payload"]});
        if found.insert(id.to_owned(),fingerprint(&[exact])).is_some() {return Err(RECONCILE);}
    }
    Ok(found)
}

// An exact current source is read only after it passes the cheap revision
// witness and the existing private checkpoint. Keep its lock through effects.
pub struct PreparedSource {
    permit: scope::SourcePermit,
    transcript: super::source::Transcript,
    receipt: PreparedReceipt,
}
struct PreparedReceipt {
    checkpoint: Checkpoint,
    state: index_receipt::State,
    exists: bool,
    fingerprint: Option<super::source::SourceFingerprint>,
    prepared_at_ms: Option<i64>,
}
pub(super) const STABLE_MS: i64 = 10 * 60 * 1000;
const DAILY_MS: i64 = 24 * 60 * 60 * 1000;
fn settled(fingerprint:Option<&super::source::SourceFingerprint>,now:i64)->bool {
    now>=0 && fingerprint.is_none_or(|fp|now.checked_sub(fp.last_changed_ms).is_some_and(|age|age>=STABLE_MS))
}
fn due(fingerprint:Option<&super::source::SourceFingerprint>,state:Option<&index_receipt::State>,now:i64)->bool {
    if !settled(fingerprint,now) {return false;}
    let Some(state)=state else {return true;};
    if state.pending.is_some() {return true;}
    match fingerprint {
        Some(fp)=>state.source_fingerprint.as_ref()!=Some(&fp.digest),
        None=>state.last_complete_ms.is_none_or(|last|now.checked_sub(last).is_some_and(|age|age>=DAILY_MS)),
    }
}
fn finish_source(state:&mut index_receipt::State,digest:Option<&str>,prepared_at_ms:Option<i64>) {
    state.source_fingerprint=digest.map(str::to_owned);
    state.last_complete_ms=prepared_at_ms.map(|start|start.max(chrono::Utc::now().timestamp_millis()));
}

/// Discovery has no authority to read or write a transcript. It can only
/// avoid a fresh permit for a not-due candidate using a read-only receipt.
pub(super) fn should_prepare(source:&scope::DiscoveredSource,now_ms:i64)->Result<super::quiet_schedule::CandidateDue,&'static str> {
    use super::quiet_schedule::{CandidateDue,QUIET_WAIT};
    if !settled(source.fingerprint.as_ref(),now_ms) {return Ok(CandidateDue::Waiting(QUIET_WAIT));}
    let state=Checkpoint::peek(&source.checkpoints,&source.checkpoint_scope,&source.source_scope)?;
    Ok(if due(source.fingerprint.as_ref(),state.as_ref(),now_ms) {CandidateDue::Due} else {CandidateDue::Current})
}

/// The real background selection boundary, with injected clock and read observation so
/// the integration fixture can witness exactly which source bodies were read.
pub fn prepare_source(
    permit: scope::SourcePermit, now_ms: i64,
    on_read: impl FnMut(),
) -> Result<Option<PreparedSource>, &'static str> {
    prepare_source_inner(permit, now_ms, None, on_read)
}

// Background callers must bind the fresh authorized revision to the observed
// quiet witness before the existing checkpoint and body-read boundary.
pub(super) fn prepare_scheduled_source(
    permit: scope::SourcePermit, now_ms: i64,
    gate: &super::quiet_schedule::BackgroundGate,
) -> Result<Option<PreparedSource>, &'static str> {
    prepare_source_inner(permit, now_ms, Some(gate), ||{})
}

fn prepare_source_inner(
    permit: scope::SourcePermit, now_ms: i64,
    gate: Option<&super::quiet_schedule::BackgroundGate>,
    mut on_read: impl FnMut(),
) -> Result<Option<PreparedSource>, &'static str> {
    active(&permit,permit.harness())?;
    let fingerprint=super::source::fingerprint(&permit).map_err(|_|"RAG source fingerprint unavailable")?;
    if fingerprint.as_ref().is_some_and(|fp|fp.digest.len()!=64 || !fp.digest.bytes().all(|b|b.is_ascii_hexdigit())) {
        return Err("RAG source fingerprint unavailable");
    }
    if let Some(gate)=gate {
        gate.verify_fresh(&permit.checkpoint_scope(),&permit.source_scope(),fingerprint.as_ref())?;
    }
    if !settled(fingerprint.as_ref(),now_ms) {
        if gate.is_some() {return Err(super::quiet_schedule::QUIET_WAIT);}
        return Ok(None);
    }
    let key=permit.checkpoint_scope();
    let scope=permit.source_scope();
    let peek=Checkpoint::peek(permit.checkpoints(),&key,&scope)?;
    if !due(fingerprint.as_ref(),peek.as_ref(),now_ms) {return Ok(None);}
    let checkpoint=Checkpoint::open(permit.checkpoints(),&key)?;
    let (state,exists)=checkpoint.load(&scope)?;
    if !due(fingerprint.as_ref(),exists.then_some(&state),now_ms) {return Ok(None);}
    active(&permit,permit.harness())?;
    on_read();
    let transcript=super::source::read(&permit).map_err(|_|"source read unavailable")?;
    let current=super::source::fingerprint(&permit).map_err(|_|"RAG source fingerprint unavailable")?;
    if current!=fingerprint {return Err("RAG source changed during read");}
    Ok(Some(PreparedSource{permit,transcript,receipt:PreparedReceipt{checkpoint,state,exists,fingerprint,prepared_at_ms:Some(now_ms)}}))
}

impl VectorIndex {
    pub async fn index_prepared_with_budget(
        &self, prepared: PreparedSource, limiter: &mut super::background::Limiter,
        on_read: impl FnMut(),
    )->Result<usize,&'static str> {
        let PreparedSource{permit,transcript,receipt}=prepared;
        let doc=Document{harness:permit.harness(),source:permit.source(),id:&transcript.id,
            title:&transcript.title,directory:&transcript.cwd};
        self.index_checked(&permit,&doc,transcript.messages,limiter,receipt,on_read).await
    }

    /// Explicit caller-supplied complete snapshot, still checked against the
    /// actual native reader before effects. It cannot record a cheap witness.
    pub async fn index_with_budget(
        &self, permit:&scope::SourcePermit, doc:&Document<'_>,
        messages:impl IntoIterator<Item=Message>, limiter:&mut super::background::Limiter,
    )->Result<usize,&'static str> {
        permit.require(doc.harness,doc.source,doc.id,doc.directory)?;
        active(permit,doc.harness)?;
        let checkpoint=Checkpoint::open(permit.checkpoints(),&permit.checkpoint_scope())?;
        let (state,exists)=checkpoint.load(&permit.source_scope())?;
        self.index_checked(permit,doc,messages,limiter,PreparedReceipt{checkpoint,state,exists,fingerprint:None,prepared_at_ms:None},
            ||{}).await
    }

    async fn index_checked(
        &self,permit:&scope::SourcePermit,doc:&Document<'_>,
        messages:impl IntoIterator<Item=Message>,limiter:&mut super::background::Limiter,
        receipt:PreparedReceipt,mut on_read:impl FnMut(),
    )->Result<usize,&'static str> {
        let PreparedReceipt{checkpoint,mut state,exists,fingerprint,prepared_at_ms}=receipt;
        let digest=fingerprint.as_ref().map(|value|value.digest.as_str());
        permit.require(doc.harness,doc.source,doc.id,doc.directory)?;
        active(permit,doc.harness)?;
        let owner=permit.owner_scope();
        let scope=permit.source_scope();
        let rows=points(doc,&owner,&scope,messages)?;
        let desired=point_entries(&rows);
        if exists&&state.pending.is_none()&&state.committed==desired {
            if prepared_at_ms.is_some() {
                finish_source(&mut state,digest,prepared_at_ms);
                active(permit,doc.harness)?;
                checkpoint.save(&state)?;
            }
            return Ok(0);
        }
        let collection=self.qdrant(self.qdrant_client.get(&self.collection)).send().await
            .map_err(|_|"Qdrant unavailable")?;
        if collection.status()!=reqwest::StatusCode::OK {return Err("collection unavailable");}
        let info=collection.json::<Value>().await.map_err(|_|"invalid collection")?;
        if !collection_contract::collection_compatible(200,&info) {return Err("incompatible collection");}
        let ids=known_ids(&state.committed,state.pending.as_ref().unwrap_or(&state.committed),&desired);
        let observed=self.readback(permit,doc,&ids).await?;
        if self.source_count(doc,&owner,&scope).await?!=observed.len() {return Err(RECONCILE);}
        let mut target=desired.clone();
        if let Some(pending)=state.pending.take() {
            let (affected,_)=batch_ids(&state.committed,&pending).ok_or(RECONCILE)?;
            if !valid_intermediate(&state.committed,&pending,&observed) {return Err(RECONCILE);}
            if observed==pending {
                // Exact recipient receipt after a dropped ACK. Finalize only
                // this batch before planning the latest source revision.
                state.committed=pending;
                if state.committed==desired {finish_source(&mut state,digest,prepared_at_ms);}
                else {finish_source(&mut state,None,None);}
                active(permit,doc.harness)?;
                checkpoint.save(&state)?;
            } else {
                // A newer edit outside the uncertain batch cannot prevent
                // its recovery. An affected ID whose intended value changed
                // remains fenced until exact old effect readback.
                if affected.iter().any(|id|pending.get(id)!=desired.get(id)) {return Err(RECONCILE);}
                target=pending.clone();
                state.pending=Some(pending);
            }
        } else if observed!=state.committed {
            // New collection starts empty. No legacy marker adoption and no
            // nonempty source without its own durable checkpoint.
            return Err(RECONCILE);
        }
        if state.committed==desired&&state.pending.is_none() {
            if !exists || (prepared_at_ms.is_some() && state.last_complete_ms.is_none()) {
                finish_source(&mut state,digest,prepared_at_ms);
                active(permit,doc.harness)?;checkpoint.save(&state)?;
            }
            return Ok(0);
        }
        let mut changed:Vec<_>=rows.into_iter().filter(|row| {
            let id=row["id"].as_str().unwrap();
            target.get(id).is_some_and(|hash|observed.get(id)!=Some(hash))
        }).collect();
        let deleted:Vec<_>=observed.keys().filter(|id|!target.contains_key(*id)).cloned().collect();
        for batch in changed.chunks_mut(limiter.batch_size()) {
            active(permit,doc.harness)?;
            limiter.acquire(doc.harness).await?;
            if let Err(error)=active(permit,doc.harness) {limiter.completed(false);return Err(error);}
            let inputs:Vec<_>=batch.iter().map(|r|r["payload"]["text"].as_str().unwrap().to_owned()).collect();
            let result=self.embed(&inputs).await;
            limiter.completed(result.as_ref().is_err_and(|failure|failure.cooldown));
            let vectors=result.map_err(|_|"embeddings unavailable")?;
            if vectors.len()!=batch.len(){return Err("embeddings unavailable");}
            for (point,vector) in batch.iter_mut().zip(vectors){point["vector"]=json!(vector);}
        }
        // Verify the current authorized source snapshot again before effects.
        // SQLite readers return a complete transaction snapshot; a new
        // committed edit between initial read and embedding cannot authorize
        // an obsolete deletion/overwrite.
        on_read();
        let fresh=super::source::read(permit).map_err(|_|"RAG source changed during read")?;
        if prepared_at_ms.is_some() {
            let current=super::source::fingerprint(permit).map_err(|_|"RAG source fingerprint unavailable")?;
            if current!=fingerprint {return Err("RAG source changed during read");}
        }
        if fresh.id!=doc.id||fresh.cwd!=doc.directory||fresh.title!=doc.title||
            point_entries(&points(doc,&owner,&scope,fresh.messages)?)!=desired {
            return Err("RAG source changed during read");
        }
        active(permit,doc.harness)?;
        if self.readback(permit,doc,&ids).await?!=observed || self.source_count(doc,&owner,&scope).await?!=observed.len(){
            return Err(RECONCILE);
        }
        for (i,batch) in changed.chunks(16).enumerate() {
            let mut after=state.pending.clone().unwrap_or_else(||state.committed.clone());
            for row in batch {
                let id=row["id"].as_str().unwrap();
                after.insert(id.to_owned(),target[id].clone());
            }
            let final_ids=(deleted.is_empty()&&i+1==changed.len().div_ceil(16)).then_some(&ids);
            self.write_batch(permit,doc,&checkpoint,&mut state,after,json!({"points":batch}),false,final_ids,prepared_at_ms.filter(|_|final_ids.is_some()&&target==desired).map(|time|(digest,time))).await?;
        }
        for (i,batch) in deleted.chunks(16).enumerate() {
            let exact: BTreeSet<_>=batch.iter().cloned().collect();
            let expected:Points=batch.iter().map(|id|(id.clone(),observed[id].clone())).collect();
            if self.readback(permit,doc,&exact).await?!=expected {return Err(RECONCILE);}
            let mut after=state.pending.clone().unwrap_or_else(||state.committed.clone());
            for id in batch {after.remove(id);}
            let final_ids=(i+1==deleted.len().div_ceil(16)).then_some(&ids);
            self.write_batch(permit,doc,&checkpoint,&mut state,after,json!({"points":batch}),true,final_ids,prepared_at_ms.filter(|_|final_ids.is_some()&&target==desired).map(|time|(digest,time))).await?;
        }
        if state.committed!=target||state.pending.is_some(){return Err(RECONCILE);}
        permit.recheck()?;
        completed_attempt(prepared_at_ms.is_some(), &target, &desired, changed.len()+deleted.len())
    }

    /// A single exact batch receipt, not an entire source intent. Known
    /// completed prefixes remain durable even if later source messages change.
    async fn write_batch(&self,permit:&scope::SourcePermit,doc:&Document<'_>,checkpoint:&Checkpoint,
        state:&mut index_receipt::State,after:Points,body:Value,delete:bool,final_ids:Option<&BTreeSet<String>>,
        final_complete:Option<(Option<&str>,i64)>)->Result<(),&'static str>{
        let (affected,is_delete)=batch_ids(&state.committed,&after).ok_or(RECONCILE)?;
        if is_delete!=delete||state.pending.as_ref().is_some_and(|pending|pending!=&after){return Err(RECONCILE);}
        active(permit,doc.harness)?;
        finish_source(state,None,None);
        state.pending=Some(after.clone());
        checkpoint.save(state)?;
        active(permit,doc.harness)?;
        let (request,unknown)=if delete {
            (self.qdrant(self.qdrant_client.post(format!("{}/points/delete?wait=true",self.collection))),"delete outcome unknown; reconciliation required")
        } else {
            (self.qdrant(self.qdrant_client.put(format!("{}/points?wait=true",self.collection))),"upsert outcome unknown; reconciliation required")
        };
        let response=request.json(&body).send().await.map_err(|_|unknown)?;
        let status=response.status().as_u16();
        if !index_receipt::completed_response(status,&response.json::<Value>().await.map_err(|_|unknown)?) {
            return Err(unknown);
        }
        let verify=final_ids.unwrap_or(&affected);
        let expected:Points=verify.iter().filter_map(|id|after.get(id).map(|hash|(id.clone(),hash.clone()))).collect();
        if self.readback(permit,doc,verify).await?!=expected||
            self.source_count(doc,&permit.owner_scope(),&permit.source_scope()).await?!=after.len(){return Err(RECONCILE);}
        active(permit,doc.harness)?;
        state.committed=after;
        state.pending=None;
        if let Some((digest,time))=final_complete {finish_source(state,digest,Some(time));}
        // The acknowledged batch remains durably pending until the next
        // pre-send checkpoint (or final save); a crash reconciles it exactly.
        if final_ids.is_some(){checkpoint.save(state)}else{Ok(())}
    }

    async fn source_count(&self,doc:&Document<'_>,owner:&str,scope:&str)->Result<usize,&'static str> {
        let response=self.qdrant(self.qdrant_client.post(format!("{}/points/count",self.collection)))
            .json(&source_count_filter(doc,owner,scope)).send().await.map_err(|_|RECONCILE)?;
        let status=response.status().as_u16();
        let body=response.json::<Value>().await.map_err(|_|RECONCILE)?;
        index_receipt::count_response(status,&body).ok_or(RECONCILE)
    }

    async fn readback(&self,permit:&scope::SourcePermit,doc:&Document<'_>,ids:&BTreeSet<String>)->Result<Points,&'static str>{
        let ids:Vec<_>=ids.iter().cloned().collect();
        let mut found=Points::new();
        for batch in ids.chunks(128) {
            active(permit,doc.harness)?;
            let response=self.qdrant(self.qdrant_client.post(format!("{}/points?consistency=all",self.collection)))
                .json(&json!({"ids":batch,"with_payload":true,"with_vector":false}))
                .send().await.map_err(|_|RECONCILE)?;
            if response.status()!=reqwest::StatusCode::OK{return Err(RECONCILE);}
            found.extend(readback_points(batch,&response.json::<Value>().await.map_err(|_|RECONCILE)?)?);
        }
        Ok(found)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stable_and_daily_eligibility_respect_completed_and_uncertain_receipts() {
        let fp=super::super::source::SourceFingerprint{digest:"a".repeat(64),last_changed_ms:1000};
        let now=1000+STABLE_MS;
        let mut state=index_receipt::State::new("fixture");
        assert!(!due(Some(&fp),None,now-1));
        assert!(due(Some(&fp),None,now));
        assert!(due(None,None,now));
        state.source_fingerprint=Some(fp.digest.clone());
        state.last_complete_ms=Some(now);
        assert!(!due(Some(&fp),Some(&state),now+DAILY_MS));
        assert!(!due(None,Some(&state),now+DAILY_MS-1));
        assert!(due(None,Some(&state),now+DAILY_MS));
        assert!(!due(None,Some(&state),now-1));
        let edit=super::super::source::SourceFingerprint{digest:"b".repeat(64),last_changed_ms:now};
        assert!(!due(Some(&edit),Some(&state),now+STABLE_MS-1));
        assert!(due(Some(&edit),Some(&state),now+STABLE_MS));
        state.source_fingerprint=None;
        state.last_complete_ms=None;
        state.pending=Some(Points::new());
        assert!(due(None,Some(&state),now));
        assert!(due(Some(&fp),Some(&state),now));
    }
    #[test]
    fn a_recovered_old_batch_is_not_complete_current_coverage() {
        let pending = Points::from([("old-batch".into(), "old-hash".into())]);
        let latest = Points::from([("old-batch".into(), "old-hash".into()), ("new-edit".into(), "new-hash".into())]);
        let result = completed_attempt(true, &pending, &latest, 1);
        assert_eq!(result, Err("RAG latest revision pending"));
        let mut coverage = super::super::coverage::Coverage::default();
        coverage.due(false);
        coverage.settle(super::super::coverage::outcome(result.map(|_| ())));
        assert_eq!((coverage.indexed, coverage.waiting), (0, 1));
        assert_eq!(completed_attempt(true, &latest, &latest, 1), Ok(1));
        // Explicit snapshot callers retain the legacy exact effect count.
        assert_eq!(completed_attempt(false, &pending, &latest, 1), Ok(1));
    }
    #[test]
    fn native_chunks_fit_operator_text_bound() {
        let doc=Document{harness:"codex",source:"fixture",id:"same",title:"fixture",directory:"/fixture"};
        let text="a😀".repeat(1300);
        let chunks=points(&doc,"owner","scope",[Message{id:"m".into(),role:"user".into(),text,timestamp_ms:1}]).unwrap();
        assert!(chunks.len()>1);
        assert!(chunks.iter().all(|row|row["payload"]["text"].as_str().unwrap().chars().count()<=1800));
    }
    #[test]
    fn exact_message_point_identity_survives_edit_and_delete() {
        let doc=Document{harness:"codex",source:"fixture",id:"same",title:"fixture",directory:"/fixture"};
        let message=|id:&str,text:&str|Message{id:id.into(),role:"user".into(),text:text.into(),timestamp_ms:1};
        let old=points(&doc,"owner-a","scope-a",[message("a","Synthetic old message sufficiently long"),message("b","Synthetic other message sufficiently long")]).unwrap();
        let new=points(&doc,"owner-a","scope-a",[message("a","Synthetic edited message sufficiently long")]).unwrap();
        assert_eq!(old[0]["id"],new[0]["id"]);
        let before=point_entries(&old);let after=point_entries(&new);
        assert_ne!(before,after);
        assert_eq!(after.len(),1);
        let other=points(&doc,"owner-b","scope-b",[message("a","Synthetic edited message sufficiently long")]).unwrap();
        assert_ne!(new[0]["id"],other[0]["id"]);
        let ids:Vec<_>=before.keys().cloned().collect();
        let found=readback_points(&ids,&json!({"status":"ok","result":new})).unwrap();
        assert_eq!(found,after);
        assert!(valid_intermediate(&before,&after,&found));
        assert!(readback_points(&ids,&json!({"status":"ok","result":other})).is_err());
        assert!(readback_points(&ids,&json!({"result":[]})).is_err());
        assert_ne!(source_count_filter(&doc,"owner-a","scope-a"),source_count_filter(&doc,"owner-b","scope-b"));
    }
}
