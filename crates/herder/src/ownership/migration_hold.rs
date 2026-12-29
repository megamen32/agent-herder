//! Immutable occupancy carried from a retired release authority.
//! Unknown legacy effects never become a successful claim or expire by time.
use crate::{
    domain::{address::Authorization, resource::ResourceRef},
    ownership::manifest::{StorageAuthority, StorageId},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{io,path::{Path,PathBuf}};
#[cfg(unix)]
use std::{fs::{self,OpenOptions},io::Read,os::unix::fs::{MetadataExt,OpenOptionsExt}};
#[cfg(all(test,windows))]
#[path = "migration_hold/windows_snapshot.rs"]
mod windows_snapshot;
#[cfg(all(test,windows))]
#[path = "migration_hold/windows_read.rs"]
mod windows_read;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub path: PathBuf,
    pub sha256: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MigrationHold {
    pub version: u8,
    pub kind: String,
    pub epoch: String,
    pub schema: String,
    pub storage_id: StorageId,
    pub resource_ref: ResourceRef,
    pub resource_revision: u64,
    pub source_project: String,
    pub source_fence: u64,
    pub source_owner: Value,
    pub source_token_hash: String,
    pub source_lease_sha256: String,
    pub archive: Evidence,
    pub outcome: String,
}
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn exact(v: &str) -> bool {
    !v.is_empty() && v.len() <= 4096 && v.trim() == v && !v.chars().any(char::is_control)
}
fn hash(v: &str) -> bool {
    v.len() == 64
        && v.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}
#[cfg(unix)]
fn sealed(path: &Path, maximum: u64) -> io::Result<Vec<u8>> {
    if !path.is_absolute() || fs::canonicalize(path)? != path {
        return Err(invalid("migration evidence path is not canonical"));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(path)?;
    let before = file.metadata()?;
    if !before.is_file()
        || before.uid() != unsafe { libc::geteuid() }
        || before.nlink() != 1
        || before.mode() & 0o777 != 0o400
        || before.len() > maximum
    {
        return Err(invalid("migration evidence is not immutable private data"));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(maximum + 1)
        .read_to_end(&mut bytes)?;
    let after = file.metadata()?;
    let named = fs::symlink_metadata(path)?;
    for m in [&after, &named] {
        if (
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
            m.mode(),
        ) != (
            before.dev(),
            before.ino(),
            before.len(),
            before.mtime(),
            before.mtime_nsec(),
            before.ctime(),
            before.ctime_nsec(),
            before.mode(),
        ) {
            return Err(invalid("migration evidence changed during read"));
        }
    }
    if bytes.len() as u64 != before.len() {
        return Err(invalid("migration evidence changed during read"));
    }
    Ok(bytes)
}
fn canonical(value: &Value) -> Value {
    match value {
        Value::Object(map) => {
            let mut entries = map.iter().collect::<Vec<_>>();
            entries.sort_by_key(|(a, _)| *a);
            Value::Object(
                entries
                    .into_iter()
                    .map(|(k, v)| (k.clone(), canonical(v)))
                    .collect(),
            )
        }
        Value::Array(rows) => Value::Array(rows.iter().map(canonical).collect()),
        other => other.clone(),
    }
}
fn validate_hold(
    bytes:&[u8],
    authority:&StorageAuthority,
    resource_ref:&ResourceRef,
    resource_revision:Option<u64>,
)->io::Result<MigrationHold>{
    let hold: MigrationHold =
        serde_json::from_slice(bytes).map_err(|_| invalid("migration hold JSON is invalid"))?;
    if hold.version != 1
        || hold.kind != "herder-legacy-resource-quarantine"
        || !exact(&hold.epoch)
        || hold.schema != authority.schema
        || hold.storage_id != authority.storage_id
        || hold.resource_ref != *resource_ref
        || hold.resource_revision == 0
        || resource_revision != Some(hold.resource_revision)
        || hold.outcome != "unknown"
        || !Path::new(&hold.source_project).is_absolute()
        || hold.source_fence == 0
        || !hash(&hold.source_token_hash)
        || !hash(&hold.source_lease_sha256)
        || !hash(&hold.archive.sha256)
    {
        return Err(invalid("migration hold identity is invalid"));
    }
    Ok(hold)
}

fn validate_archive(hold:&MigrationHold,original:&[u8])->io::Result<()>{
    if digest(original) != hold.archive.sha256 {
        return Err(invalid("migration archive digest differs"));
    }
    let ledger: Value = serde_json::from_slice(original)
        .map_err(|_| invalid("migration archive JSON is invalid"))?;
    let lease = ledger
        .get("projects")
        .and_then(|p| p.get(&hold.source_project))
        .and_then(|p| p.get("lease"))
        .ok_or_else(|| invalid("legacy owner evidence is missing"))?;
    if ledger.get("version").and_then(Value::as_u64) != Some(1)
        || lease.get("fence").and_then(Value::as_u64) != Some(hold.source_fence)
        || lease.get("owner") != Some(&hold.source_owner)
        || lease.get("tokenHash").and_then(Value::as_str) != Some(hold.source_token_hash.as_str())
        || digest(&serde_json::to_vec(&canonical(lease)).map_err(io::Error::other)?)
            != hold.source_lease_sha256
    {
        return Err(invalid("migration hold does not bind the original owner"));
    }
    Ok(())
}

#[cfg(unix)]
pub fn read(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
) -> io::Result<Option<MigrationHold>> {
    let (dir, marker) = authority.read_local_resource_marker(resource_ref, authorization)?;
    let path = dir.join("migration-hold.json");
    match fs::symlink_metadata(&path) {
        Ok(_) => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let bytes = sealed(&path, 65536)?;
    let hold=validate_hold(&bytes,authority,resource_ref,marker.descriptor.as_ref().map(|d|d.revision))?;
    let original=sealed(&hold.archive.path,16*1024*1024)?;
    validate_archive(&hold,&original)?;
    Ok(Some(hold))
}

/// The deployed legacy hold embeds an absolute archive path. A verified
/// Windows profile root alone cannot establish that arbitrary historical
/// path, nor the resource marker's authority. Never report a clear resource
/// before those exact native bindings exist.
#[cfg(not(unix))]
pub fn read(
    _authority:&StorageAuthority,_resource_ref:&ResourceRef,_authorization:Authorization,
)->io::Result<Option<MigrationHold>>{
    Err(io::Error::new(io::ErrorKind::Unsupported,"protected Windows migration hold authority unavailable"))
}

pub fn ensure_clear(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
) -> io::Result<()> {
    if read(authority, resource_ref, authorization)?.is_some() {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "resource has unresolved legacy migration occupancy",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod portable_evidence_tests {
    use super::*;
    use crate::{domain::address::NodeRef,ownership::manifest::AuthorityRoute};

    #[test]
    fn exact_legacy_owner_evidence_remains_unknown_and_rejects_tamper() {
        #[cfg(unix)]
        let project="/synthetic/legacy";
        #[cfg(windows)]
        let project=r"C:\synthetic\legacy";
        let authority=StorageAuthority{storage_id:StorageId("storage".into()),
            authority_node:NodeRef("node".into()),root:project.into(),
            schema:"v1".into(),route:AuthorityRoute::Local};
        let resource=ResourceRef("fixture-resource".into());
        let token="a".repeat(64);
        let owner=serde_json::json!({"principal":"fixture-owner"});
        let lease=serde_json::json!({"fence":3,"owner":owner,"tokenHash":token});
        let ledger=serde_json::json!({"version":1,"projects":{(project):{"lease":lease}}});
        let archive=serde_json::to_vec(&ledger).unwrap();
        let lease=&ledger["projects"][project]["lease"];
        let hold=MigrationHold{version:1,kind:"herder-legacy-resource-quarantine".into(),epoch:"fixture".into(),
            schema:authority.schema.clone(),storage_id:authority.storage_id.clone(),resource_ref:resource.clone(),
            resource_revision:7,source_project:project.into(),source_fence:3,source_owner:lease["owner"].clone(),
            source_token_hash:token,source_lease_sha256:digest(&serde_json::to_vec(&canonical(lease)).unwrap()),
            archive:Evidence{path:Path::new(project).join("archive.json"),sha256:digest(&archive)},outcome:"unknown".into()};
        let decoded=validate_hold(&serde_json::to_vec(&hold).unwrap(),&authority,&resource,Some(7)).unwrap();
        assert_eq!(decoded,hold);
        assert!(validate_archive(&decoded,&archive).is_ok());
        assert!(validate_archive(&decoded,b"{}").is_err());
        assert!(validate_hold(&serde_json::to_vec(&hold).unwrap(),&authority,&resource,Some(8)).is_err());
        let mut false_clear=hold.clone();false_clear.outcome="success".into();
        assert!(validate_hold(&serde_json::to_vec(&false_clear).unwrap(),&authority,&resource,Some(7)).is_err());
        #[cfg(windows)]
        assert_eq!(ensure_clear(&authority,&resource,Authorization::Authorized).unwrap_err().kind(),io::ErrorKind::Unsupported);
    }
}
