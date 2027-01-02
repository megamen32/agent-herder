//! Canonical owner-visible session scope for semantic indexing. The text of a
//! session comes from herder's own word index, never a native transcript.
mod authority;
// Bounded metadata traversal only; not wired into indexing/source permits.
#[allow(dead_code)]
mod metadata_paging;
// Private bounded snapshot traversal; no background/index activation.
#[allow(dead_code)]
mod metadata_sweep;
mod corpus;
mod injected;
mod paths;

use crate::domain::address::{InstanceRef, SessionAddress, SessionRef};
use sha2::{Digest, Sha256};
use std::{io::Read, path::{Path, PathBuf}};

pub const REGISTRY_LIMIT: usize = 2048;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct IndexSource {
    pub harness: String,
    /// Exact native session ID; no filesystem walk or body read in discovery.
    pub source: String,
}

/// Metadata-only observation for deciding whether a fresh permit is needed.
/// It cannot authorize any body read, indexing effect or search visibility.
pub(super) struct DiscoveredSource {
    pub(super) source:IndexSource,
    pub(super) fingerprint:Option<super::source::SourceFingerprint>,
    pub(super) checkpoint_scope:String,
    pub(super) source_scope:String,
    pub(super) checkpoints:PathBuf,
    pub(super) partial: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    harness: String,
    source: String,
    /// Declared registration workspace, empty when none was declared.
    project: PathBuf,
    owner_profile: PathBuf,
    principal: String,
    address: SessionAddress,
    session_ref: SessionRef,
}

pub struct IndexScope {
    owner_profile: PathBuf,
}

/// Every harness whose sessions herder keeps in its word index. Only public
/// registrations prove visibility here: a session of the separate enrollment
/// path is never a member.
pub fn supports_semantic(harness: &str) -> bool {
    crate::adapters::profiles::profile(harness).indexed_search
}

/// Pure: a supported harness is indexed unless the settings switch it off.
pub fn switched_on(options: &serde_json::Value, harness: &str) -> bool {
    options["enabled"] == true && options["harnesses"][harness] != false
}
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 4096 && !id.chars().any(char::is_control)
}
fn excluded(denied: &[PathBuf], file: &Path, project: &Path) -> bool {
    denied.iter().any(|root| file.starts_with(root) || project.starts_with(root))
}

fn excluded_roots(options: &serde_json::Value) -> Result<Vec<PathBuf>, &'static str> {
    let Some(value) = options.get("excludedFolders") else { return Ok(Vec::new()); };
    let roots = value.as_array().ok_or("invalid RAG excluded folders")?;
    roots.iter().map(|value| {
        let path = PathBuf::from(value.as_str().ok_or("invalid RAG excluded folders")?);
        if !paths::lexically_exact(&path) { return Err("invalid RAG excluded folders"); }
        Ok(path)
    }).collect()
}
fn denied_roots() -> Result<Vec<PathBuf>, &'static str> {
    excluded_roots(&super::settings()["options"])
}

/// The protected launcher identity already authorized by the owner router.
pub struct SemanticOwner<'a>{
    pub profile:Option<&'a Path>,
    pub principal:&'a str,
    pub generation:&'a str,
    pub harness:&'a str,
    pub db:&'a Path,
    pub gate:&'a Path,
}

/// Fresh semantic result exclusion after the caller has re-established
/// canonical registration membership. When exclusions are configured, a hit
/// stays only if its project is the session's current declared workspace.
pub fn semantic_project_allowed(
    db:&rusqlite::Connection,session:&SessionRef,address:&SessionAddress,owner:&SemanticOwner<'_>,project:&str,options:&serde_json::Value,
)->bool{
    let Ok(denied)=excluded_roots(options) else { return false; };
    if denied.is_empty() { return true; }
    let path=Path::new(project);
    if excluded(&denied,path,path) || authority::owner_matches(owner,address,&denied).is_err() { return false; }
    let Ok(current)=authority::workspace_project(db,session) else { return false; };
    project_allowed_with_current(db,session,path,&current,&denied)
}

fn project_allowed_with_current(
    db:&rusqlite::Connection,session:&SessionRef,project:&Path,current:&Path,denied:&[PathBuf],
)->bool{
    if denied.is_empty() { return true; }
    let known=|path:&Path|path.as_os_str().is_empty() || path==Path::new("/") || paths::lexically_exact(path);
    if !known(project) || !known(current) || project!=current || excluded(denied,project,current) { return false; }
    authority::workspace_allowed(db,session,denied).unwrap_or(false)
}

pub use authority::{registered_candidates,registered_visible};

/// Activation state still uses the protected, canonical local-file boundary.
pub(super) fn read_private_activation(path: &Path) -> Result<Vec<u8>, &'static str> {
    let file = paths::private_file(path)?;
    let mut bytes = Vec::new();
    file.take(1_048_577).read_to_end(&mut bytes).map_err(|_| "RAG activation unavailable")?;
    if bytes.len() > 1_048_576 { return Err("RAG activation unavailable"); }
    Ok(bytes)
}

impl IndexScope {
    /// The caller supplies an existing trusted launcher profile, not a RAG
    /// specific allowlist. No source body or native history is read here.
    pub fn for_owner_profile(path: PathBuf) -> Result<Self, &'static str> {
        paths::private_file(&path)?;
        Ok(Self { owner_profile:path })
    }

    pub(super) fn discovered_sources(&self)->Result<authority::Discovery,&'static str> {
        authority::discovered_sources(&self.owner_profile,&denied_roots()?)
    }

    pub fn authorize(&self, harness:&str, source:&str) -> Result<SourcePermit,&'static str> {
        let (record,generation,revision,()) = authority::resolve_with(&self.owner_profile,harness,source,&denied_roots()?,|_,_|Ok(()))?;
        let checkpoints = self.owner_profile.parent().ok_or("RAG owner authority unavailable")?.join("rag-qwen1024-v1.checkpoints");
        Ok(SourcePermit { record,generation,revision,checkpoints })
    }
}

/// Opaque current owner registration and the word index revision it was
/// granted at. No caller-supplied path, ID or grant.
pub struct SourcePermit {
    record:Record,
    generation:String,
    revision:String,
    checkpoints:PathBuf,
}
impl SourcePermit {
    pub fn harness(&self)->&str { &self.record.harness }
    pub fn source(&self)->&str { &self.record.source }
    pub(super) fn native_id(&self)->&str { &self.record.address.native_session_id }
    pub(super) fn project_label(&self)->Result<&str,&'static str> {
        self.record.project.to_str().ok_or("RAG source identity mismatch")
    }
    pub(super) fn require(&self,harness:&str,source:&str,native:&str,project:&str)->Result<(),&'static str> {
        if harness!=self.harness() || source!=self.source() { return Err("RAG source identity mismatch"); }
        if native!=self.native_id() || Path::new(project)!=self.record.project { return Err("RAG source identity mismatch"); }
        self.recheck()
    }
    /// Re-evaluate the exact native ID rather than replay an old grant. A
    /// moved/revoked session never acquires a different owner's grant, and a
    /// changed word index revision is a changed source.
    fn current<T>(&self,with:impl FnOnce(&rusqlite::Connection,&str)->Result<T,&'static str>)->Result<T,&'static str> {
        let (current,generation,revision,value) = authority::resolve_with(&self.record.owner_profile,self.harness(),self.native_id(),&denied_roots()?,with)?;
        if generation!=self.generation || current!=self.record { return Err("RAG scope changed"); }
        if revision!=self.revision { return Err("RAG source changed during read"); }
        Ok(value)
    }
    pub(super) fn recheck(&self)->Result<(),&'static str> { self.current(|_,_|Ok(())) }
    /// The session's messages as the word index holds them, read in the same
    /// transaction that proves registration and revision.
    pub(super) fn messages(&self)->Result<Vec<super::indexing::Message>,&'static str> {
        self.current(|db,key|corpus::rows(db,key)).map(corpus::messages)
    }
    /// Recheck full authority before returning a witness for an actual read.
    pub(super) fn metadata_fingerprint(&self)->Result<Option<super::source::SourceFingerprint>,&'static str> {
        self.recheck()?;
        corpus_witness(&self.record,&self.generation,&self.revision).map(Some)
    }
    pub(super) fn owner_scope(&self)->String {
        owner_scope(&self.record.principal,&self.record.address.instance,&self.generation,self.harness())
    }
    pub(super) fn source_scope(&self)->String {
        record_source_scope(&self.record,&self.generation)
    }
    pub(super) fn checkpoint_scope(&self)->String {
        checkpoint_scope(&self.record.principal,&self.record.address,self.harness())
    }
    pub(super) fn checkpoints(&self)->&Path { &self.checkpoints }
}

fn record_source_scope(record:&Record,generation:&str)->String {
    digest(&[owner_scope(&record.principal,&record.address.instance,generation,&record.harness),
        record.session_ref.0.clone(),record.address.native_session_id.clone()])
}
/// The word index revision is the whole change witness; it has no quiet
/// period of its own because it moves only after herder stored a change.
fn corpus_witness(record:&Record,generation:&str,revision:&str)->Result<super::source::SourceFingerprint,&'static str> {
    corpus_witness_for_scope(record,&record_source_scope(record,generation),revision)
}
fn corpus_witness_for_scope(record:&Record,source_scope:&str,revision:&str)->Result<super::source::SourceFingerprint,&'static str> {
    let fields=vec!["rag-source-word-index-v3".into(),revision.into(),source_scope.into(),
        record.project.to_str().ok_or("RAG source identity mismatch")?.into()];
    Ok(super::source::SourceFingerprint{digest:digest(&fields),last_changed_ms:0})
}
fn discovered(record:Record,generation:&str,revision:&str,partial:bool)->Result<DiscoveredSource,&'static str> {
    // Same immutable record and revision from this discovery snapshot. Hash
    // its source scope once for both the fingerprint and scheduler key; fresh
    // SourcePermit checks still independently recompute their own witness.
    let source_scope=record_source_scope(&record,generation);
    let fingerprint=Some(corpus_witness_for_scope(&record,&source_scope,revision)?);
    Ok(DiscoveredSource{
        source:IndexSource{harness:record.harness.clone(),source:record.source.clone()},
        fingerprint, checkpoint_scope:checkpoint_scope(&record.principal,&record.address,&record.harness),
        source_scope,
        checkpoints:record.owner_profile.parent().ok_or("RAG owner authority unavailable")?.join("rag-qwen1024-v1.checkpoints"),
        partial,
    })
}

fn digest(parts: &[String]) -> String {
    let data = serde_json::to_vec(parts).expect("strings serialize");
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
pub fn owner_scope(
    principal: &str,
    instance: &InstanceRef,
    generation: &str,
    harness: &str,
) -> String {
    digest(&[
        "rag-owner-v1".into(),
        principal.into(),
        instance.node.0.clone(),
        instance.instance_id.clone(),
        generation.into(),
        harness.into(),
    ])
}

fn checkpoint_scope(principal: &str, address: &SessionAddress, harness: &str) -> String {
    digest(&[
        "rag-checkpoint-v1".into(),
        principal.into(),
        address.instance.node.0.clone(),
        address.instance.instance_id.clone(),
        address.native_session_id.clone(),
        harness.into(),
    ])
}

#[cfg(test)]
mod tests;
