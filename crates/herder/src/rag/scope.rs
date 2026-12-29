//! Canonical owner-visible session scope for semantic indexing.
mod authority;
mod paths;

use crate::domain::address::{InstanceRef, SessionAddress, SessionRef};
use sha2::{Digest, Sha256};
use std::{fs::File, io::Read, path::{Path, PathBuf}};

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
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Record {
    harness: String,
    source: String,
    project: PathBuf,
    owner_profile: PathBuf,
    principal: String,
    address: SessionAddress,
    session_ref: SessionRef,
    file: PathBuf,
}

pub struct IndexScope {
    owner_profile: PathBuf,
}

/// Native semantic sources use the same trusted local reader capability.
pub fn supports_native(harness: &str) -> bool {
    let profile=crate::adapters::profiles::profile(harness);
    profile.search_refresh&&(profile.rollout||profile.sqlite.is_some())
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
/// canonical registration membership. When exclusions are configured, no
/// stale vector directory or declared workspace alone establishes native cwd.
pub fn semantic_project_allowed(
    db:&rusqlite::Connection,session:&SessionRef,address:&SessionAddress,owner:&SemanticOwner<'_>,project:&str,options:&serde_json::Value,
)->bool{
    let Ok(denied)=excluded_roots(options) else { return false; };
    if denied.is_empty() { return true; }
    // Refuse the known excluded payload before touching native metadata.
    let path=Path::new(project);
    if !paths::lexically_exact(path) || excluded(&denied,path,path) { return false; }
    let Ok(current)=authority::current_project(owner,address,&denied) else { return false; };
    project_allowed_with_current(db,session,path,&current,&denied)
}

fn project_allowed_with_current(
    db:&rusqlite::Connection,session:&SessionRef,project:&Path,current:&Path,denied:&[PathBuf],
)->bool{
    if denied.is_empty() { return true; }
    if !paths::lexically_exact(project) || !paths::lexically_exact(current) || project!=current
        || excluded(denied,project,current) { return false; }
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

    pub(super) fn sources(&self) -> Result<Vec<IndexSource>, &'static str> {
        authority::sources(&self.owner_profile,&denied_roots()?)
    }

    pub(super) fn discovered_sources(&self)->Result<Vec<DiscoveredSource>,&'static str> {
        authority::discovered_sources(&self.owner_profile,&denied_roots()?)
    }

    pub fn authorize(&self, harness:&str, source:&str) -> Result<SourcePermit,&'static str> {
        let (record,generation,pin) = authority::resolve(&self.owner_profile,harness,source,&denied_roots()?)?;
        let rollout_stamp = crate::adapters::profiles::profile(harness).rollout.then(||paths::stamp(&pin)).transpose()?;
        let checkpoints = self.owner_profile.parent().ok_or("RAG owner authority unavailable")?.join("rag-qwen1024-v1.checkpoints");
        Ok(SourcePermit { record,generation,pin,rollout_stamp,checkpoints })
    }
}

/// Opaque current owner registration and exact native metadata/file proof.
/// No caller-supplied inode, arbitrary transcript path, or grant.
pub struct SourcePermit {
    record:Record,
    generation:String,
    pin:File,
    rollout_stamp:Option<paths::Stamp>,
    checkpoints:PathBuf,
}
impl SourcePermit {
    pub(super) fn file(&self)->&Path { &self.record.file }
    pub(super) fn native_id(&self)->&str { &self.record.address.native_session_id }
    pub fn harness(&self)->&str { &self.record.harness }
    pub fn source(&self)->&str { &self.record.source }
    pub(super) fn open_file(&self)->Result<File,&'static str> {
        self.recheck_file()?;
        self.pin.try_clone().map_err(|_|"RAG source unavailable")
    }
    pub(super) fn recheck_file(&self)->Result<(),&'static str> {
        self.check_scope()?;
        paths::verify_source(&self.record.file,&self.pin)?;
        if let Some(expected)=self.rollout_stamp {
            if paths::stamp(&self.pin)?!=expected { return Err("RAG source changed during read"); }
        }
        Ok(())
    }
    pub(super) fn verify_metadata(&self,native:&str,project:&str)->Result<(),&'static str> {
        if native!=self.native_id() || Path::new(project)!=self.record.project {
            return Err("RAG source identity mismatch");
        }
        self.check_scope()
    }
    pub(super) fn require(&self,harness:&str,source:&str,native:&str,project:&str)->Result<(),&'static str> {
        if harness!=self.harness() || source!=self.source() { return Err("RAG source identity mismatch"); }
        if native!=self.native_id() || Path::new(project)!=self.record.project { return Err("RAG source identity mismatch"); }
        self.recheck()
    }
    fn check_scope(&self)->Result<(),&'static str> {
        // Re-evaluate the exact native ID rather than replay the old CLI path.
        // A moved/revoked source must never acquire a different owner's grant.
        let (current,generation,_) = authority::resolve(&self.record.owner_profile,self.harness(),self.native_id(),&denied_roots()?)?;
        if generation!=self.generation || current!=self.record { return Err("RAG scope changed"); }
        Ok(())
    }
    pub(super) fn recheck(&self)->Result<(),&'static str> { self.recheck_file() }
    /// Recheck full authority before returning a witness for an actual read.
    pub(super) fn metadata_fingerprint(&self)->Result<Option<super::source::SourceFingerprint>,&'static str> {
        self.recheck_file()?;
        if let Some(expected)=self.rollout_stamp {
            let actual=paths::stamp(&self.pin)?;
            if actual!=expected { return Err("RAG source changed during read"); }
            return rollout_witness(&self.record,&self.generation,actual).map(Some);
        }
        let revision=authority::sqlite_revision(&self.record,&self.pin)?;
        sqlite_witness(&self.record,&self.generation,&self.pin,revision)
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
fn witness(record:&Record,generation:&str,mut fields:Vec<String>,changed:i64)->Result<super::source::SourceFingerprint,&'static str> {
    fields.extend([record_source_scope(record,generation),
        record.file.to_str().ok_or("RAG source identity mismatch")?.into(),
        record.project.to_str().ok_or("RAG source identity mismatch")?.into()]);
    Ok(super::source::SourceFingerprint{digest:digest(&fields),last_changed_ms:changed})
}
fn rollout_witness(record:&Record,generation:&str,stamp:paths::Stamp)->Result<super::source::SourceFingerprint,&'static str> {
    let (mut fields,changed)=stamp.fingerprint()?;
    fields.push("rag-source-rollout-v1".into());
    witness(record,generation,fields,changed)
}
fn sqlite_witness(record:&Record,generation:&str,pin:&File,revision:Option<i64>)->Result<Option<super::source::SourceFingerprint>,&'static str> {
    let Some(changed)=revision else {return Ok(None);};
    let (dev,ino)=paths::file_identity(pin)?;
    // The provider owns session.time_updated and advances it for transcript
    // mutations. Direct edits outside that provider contract are not a revision.
    witness(record,generation,vec!["rag-source-sqlite-v1".into(),dev.to_string(),ino.to_string(),changed.to_string()],changed).map(Some)
}
fn discovered(record:Record,generation:&str,fingerprint:Option<super::source::SourceFingerprint>)->Result<DiscoveredSource,&'static str> {
    Ok(DiscoveredSource{
        source:IndexSource{harness:record.harness.clone(),source:record.source.clone()},
        fingerprint, checkpoint_scope:checkpoint_scope(&record.principal,&record.address,&record.harness),
        source_scope:record_source_scope(&record,generation),
        checkpoints:record.owner_profile.parent().ok_or("RAG owner authority unavailable")?.join("rag-qwen1024-v1.checkpoints"),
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
