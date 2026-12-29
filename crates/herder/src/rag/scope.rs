//! Explicit owner-authorized, per-session RAG scope. No broad enrollment.
mod authority;
mod paths;

use crate::{
    adapters::profiles::profile,
    domain::address::{InstanceRef, SessionAddress, SessionRef},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u8,
    denied_roots: Vec<PathBuf>,
    allowed: Vec<Record>,
}

/// The private operator manifest binds an exact already-registered source, not a
/// name inferred from the transcript. Files must be independently verified by the operator.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    harness: String,
    source: String,
    project: PathBuf,
    owner_profile: PathBuf,
    principal: String,
    address: SessionAddress,
    session_ref: SessionRef,
    file: PathBuf,
    device: u64,
    inode: u64,
}

pub struct IndexScope {
    allowed: BTreeMap<(String, String), Record>,
    denied: Vec<PathBuf>,
    manifest: PathBuf,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 4096 && !id.chars().any(char::is_control)
}
fn record_valid(record: &Record) -> bool {
    let caps = profile(&record.harness);
    let source_matches = if caps.rollout {
        Path::new(&record.source).as_os_str() == record.file.as_os_str()
    } else if caps.sqlite.is_some() {
        record.source == record.address.native_session_id
    } else {
        false
    };
    source_matches
        && [
            record.harness.as_str(),
            &record.source,
            &record.principal,
            &record.address.instance.node.0,
            &record.address.instance.instance_id,
            &record.address.native_session_id,
            &record.session_ref.0,
        ]
        .into_iter()
        .all(valid_id)
        && [&record.project, &record.owner_profile, &record.file]
            .into_iter()
            .all(|p| paths::absolute(p))
        && record.inode != 0
}
fn parse(raw: &str) -> Result<Manifest, &'static str> {
    let document: Manifest = serde_json::from_str(raw).map_err(|_| "invalid RAG scope manifest")?;
    if document.version != 2
        || document.denied_roots.is_empty()
        || document.allowed.is_empty()
        || !document
            .denied_roots
            .iter()
            .all(|p| paths::lexically_exact(p))
        || !document.allowed.iter().all(record_valid)
    {
        return Err("invalid RAG scope manifest");
    }
    Ok(document)
}
fn excluded(denied: &[PathBuf], file: &Path, project: &Path) -> bool {
    denied
        .iter()
        .any(|root| file.starts_with(root) || project.starts_with(root))
}

/// Activation state uses exactly the protected manifest's local-file boundary.
pub(super) fn read_private_activation(path: &Path) -> Result<Vec<u8>, &'static str> {
    let file = paths::private_manifest(path)?;
    let mut bytes = Vec::new();
    file.take(1_048_577).read_to_end(&mut bytes).map_err(|_| "RAG activation unavailable")?;
    if bytes.len() > 1_048_576 {
        return Err("RAG activation unavailable");
    }
    Ok(bytes)
}

impl IndexScope {
    pub fn configured() -> Result<Self, &'static str> {
        paths::require_supported()?;
        let path = env::var_os("AGENT_HERDER_RAG_SCOPE_FILE").ok_or("RAG scope required")?;
        Self::read(PathBuf::from(path))
    }
    fn read(path: PathBuf) -> Result<Self, &'static str> {
        paths::require_supported()?;
        let file = paths::private_manifest(&path).map_err(|_| "RAG scope unavailable")?;
        let mut raw = String::new();
        file.take(1_048_577)
            .read_to_string(&mut raw)
            .map_err(|_| "invalid RAG scope manifest")?;
        if raw.len() > 1_048_576 {
            return Err("invalid RAG scope manifest");
        }
        let doc = parse(&raw)?;
        let mut allowed = BTreeMap::new();
        for item in doc.allowed {
            let key = (item.harness.clone(), item.source.clone());
            if allowed.insert(key, item).is_some() {
                return Err("duplicate RAG scope source");
            }
        }
        // Exclusion roots are owner-prevalidated lexical names. Never stat or
        // canonicalize a prohibited root. The private manifest is required.
        Ok(Self {
            allowed,
            denied: doc.denied_roots,
            manifest: path,
        })
    }

    pub fn authorize(&self, harness: &str, source: &str) -> Result<SourcePermit, &'static str> {
        let record = self
            .allowed
            .get(&(harness.into(), source.into()))
            .ok_or("RAG scope denied")?;
        if excluded(&self.denied, &record.file, &record.project)
            || excluded(&self.denied, &record.owner_profile, &record.project)
        {
            return Err("RAG scope denied");
        }
        paths::canonical_dir(&record.project)?;
        let generation = authority::verify(record, &self.denied)?;
        // Only after verified owner/session membership, inspect the exact pinned file.
        let pin = paths::open_source(&record.file, record.device, record.inode)?;
        let rollout_stamp = profile(&record.harness)
            .rollout
            .then(|| paths::stamp(&pin))
            .transpose()?;
        Ok(SourcePermit {
            record: record.clone(),
            generation,
            pin,
            rollout_stamp,
            receipts: record
                .owner_profile
                .parent()
                .ok_or("RAG owner authority unavailable")?
                .join("rag-qwen1024-v1.receipts"),
            manifest: self.manifest.clone(),
        })
    }
}

/// Opaque proof: only a protected manifest entry plus current verified owner
/// membership, source identity and exclusion roots can produce this value.
pub struct SourcePermit {
    record: Record,
    generation: String,
    pin: File,
    rollout_stamp: Option<paths::Stamp>,
    receipts: PathBuf,
    manifest: PathBuf,
}
impl SourcePermit {
    pub fn file(&self) -> &Path {
        &self.record.file
    }
    pub fn native_id(&self) -> &str {
        &self.record.address.native_session_id
    }
    pub fn open_file(&self) -> Result<File, &'static str> {
        self.recheck_file()?;
        self.pin.try_clone().map_err(|_| "RAG source unavailable")
    }
    pub fn recheck_file(&self) -> Result<(), &'static str> {
        self.check_scope()?;
        paths::verify_source(
            &self.record.file,
            &self.pin,
            self.record.device,
            self.record.inode,
        )?;
        if let Some(expected) = self.rollout_stamp {
            if paths::stamp(&self.pin)? != expected {
                return Err("RAG source changed during read");
            }
        }
        Ok(())
    }
    pub fn verify_metadata(&self, native: &str, project: &str) -> Result<(), &'static str> {
        if native != self.native_id() || Path::new(project) != self.record.project {
            return Err("RAG source identity mismatch");
        }
        self.check_scope()?;
        paths::canonical_dir(Path::new(project))
    }
    pub(super) fn require(
        &self,
        harness: &str,
        source: &str,
        native: &str,
        project: &str,
    ) -> Result<(), &'static str> {
        if harness != self.record.harness || source != self.record.source {
            return Err("RAG source identity mismatch");
        }
        self.verify_metadata(native, project)?;
        self.recheck()
    }
    fn check_scope(&self) -> Result<IndexScope, &'static str> {
        let scope = IndexScope::read(self.manifest.clone())?;
        if scope
            .allowed
            .get(&(self.record.harness.clone(), self.record.source.clone()))
            != Some(&self.record)
            || excluded(&scope.denied, &self.record.file, &self.record.project)
            || excluded(
                &scope.denied,
                &self.record.owner_profile,
                &self.record.project,
            )
        {
            return Err("RAG scope changed");
        }
        Ok(scope)
    }
    pub(super) fn recheck(&self) -> Result<(), &'static str> {
        let scope = self.check_scope()?;
        self.recheck_file()?;
        paths::canonical_dir(&self.record.project)?;
        let generation = authority::verify(&self.record, &scope.denied)?;
        if generation != self.generation {
            return Err("RAG authority changed");
        }
        Ok(())
    }
    pub(super) fn owner_scope(&self) -> String {
        owner_scope(
            &self.record.principal,
            &self.record.address.instance,
            &self.generation,
            &self.record.harness,
        )
    }
    pub(super) fn source_scope(&self) -> String {
        digest(&[
            self.owner_scope(),
            self.record.session_ref.0.clone(),
            self.native_id().into(),
        ])
    }
    pub(super) fn attempt_scope(&self) -> String {
        // Unlike the vector scope, this survives an authority generation change;
        // a lost upsert receipt must not be bypassed by re-enrollment.
        attempt_scope(
            &self.record.principal,
            &self.record.address,
            &self.record.harness,
        )
    }
    pub(super) fn receipts(&self) -> &Path {
        &self.receipts
    }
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

fn attempt_scope(principal: &str, address: &SessionAddress, harness: &str) -> String {
    digest(&[
        "rag-attempt-v1".into(),
        principal.into(),
        address.instance.node.0.clone(),
        address.instance.instance_id.clone(),
        address.native_session_id.clone(),
        harness.into(),
    ])
}

#[cfg(test)]
mod tests;
