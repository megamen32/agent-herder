//! Lease queue file edge: directory layout and JSONL read and replace.

use super::types::*;
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

pub fn directory() -> PathBuf {
    std::env::var_os("HERDER_LEASE_DIR")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(default_directory)
}
#[cfg(not(test))]
fn default_directory() -> PathBuf {
    std::env::home_dir()
        .unwrap_or_else(|| PathBuf::from("/nonexistent"))
        .join(".herder/leases")
}
/// Unit tests once left thousands of resources in the owner's own directory.
#[cfg(test)]
fn default_directory() -> PathBuf {
    std::env::temp_dir().join(format!("herder-test-leases-{}", std::process::id()))
}
// Percent-encode bytes other than portable filename characters, including '%'.

pub fn files(dir: &Path, resource: &str) -> Value {
    let name = basename(resource);
    json!({"lease":dir.join(format!("{name}.lease")), "queue":dir.join(format!("{name}.queue"))})
}
pub(super) fn read(path: &Path, warnings: &mut Vec<String>) -> io::Result<VecDeque<Entry>> {
    let data = match fs::read(path) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(VecDeque::new()),
        Err(e) => return Err(e),
    };
    let mut entries = VecDeque::new();
    for (i, line) in data
        .split(|b| *b == b'\n')
        .enumerate()
        .filter(|(_, line)| !line.is_empty())
    {
        match serde_json::from_slice::<Entry>(line) {
            Ok(e) if !e.session_id.is_empty() && !e.queue_id.is_empty() && e.ttl > 0 => {
                entries.push_back(e)
            }
            _ => warnings.push(format!(
                "skipped malformed record in {} line {}",
                path.display(),
                i + 1
            )),
        }
    }
    Ok(entries)
}
pub(super) fn replace<'a>(path: &Path, entries: impl Iterator<Item = &'a Entry>) -> io::Result<()> {
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().unwrap().to_string_lossy()
    ));
    let mut output = OpenOptions::new()
        .write(true)
        .truncate(true)
        .create(true)
        .mode(0o600)
        .open(&tmp)?;
    for entry in entries {
        crate::json_file::to_writer(&mut output, entry)?;
        output.write_all(b"\n")?;
    }
    output.sync_all()?;
    fs::rename(tmp, path)
}

/// Neither a holder nor a queue: a status of this resource has nothing to say.
pub(super) fn unused(dir: &Path, resource: &str) -> bool {
    let name = basename(resource);
    ["lease", "queue"].iter().all(|kind| {
        match fs::metadata(dir.join(format!("{name}.{kind}"))) {
            Ok(file) => file.len() == 0,
            Err(error) => error.kind() == io::ErrorKind::NotFound,
        }
    })
}

pub fn resources(dir: &Path) -> io::Result<Vec<String>> {
    let mut result = HashSet::new();
    for entry in fs::read_dir(dir)? {
        let file = entry?.file_name();
        let Some(stem) = file.to_str().and_then(|s| {
            s.strip_suffix(".queue")
                .or_else(|| s.strip_suffix(".lease"))
        }) else {
            continue;
        };
        let mut bytes = Vec::new();
        let mut input = stem.bytes();
        while let Some(b) = input.next() {
            if b == b'%' {
                let hex: Vec<u8> = input.by_ref().take(2).collect();
                let Some(value) = std::str::from_utf8(&hex)
                    .ok()
                    .and_then(|s| u8::from_str_radix(s, 16).ok())
                else {
                    break;
                };
                bytes.push(value);
            } else {
                bytes.push(b);
            }
        }
        if let Ok(resource) = String::from_utf8(bytes)
            && basename(&resource) == stem
        {
            result.insert(resource);
        }
    }
    Ok(result.into_iter().collect())
}

pub(super) fn basename(resource: &str) -> String {
    resource
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}
