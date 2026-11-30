//! All descendant filesystem operations use directory descriptors and single components.
use super::transcript_digest::{digest, parse_document};
use base64::{Engine, engine::general_purpose::STANDARD};
use herder::mcp::catalog::ExportOptions;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CString, OsStr},
    fs::File,
    io::{self, BufRead, Read, Seek, SeekFrom, Write},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path},
    sync::atomic::{AtomicU64, Ordering},
};

const INLINE_CAP: usize = 8192;
static SERIAL: AtomicU64 = AtomicU64::new(0);
fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect()
}
fn inline_allowed(bytes: usize) -> bool {
    bytes <= INLINE_CAP
}
fn stem(id: &str) -> String {
    let clean: String = id
        .chars()
        .take(120)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean == id && !matches!(id, "" | "." | "..") {
        return clean;
    }
    format!("{}-{}", clean, &hash(id.as_bytes())[..10])
}
fn open(dir: &File, name: &OsStr, flags: i32) -> io::Result<File> {
    let name = CString::new(name.as_bytes())?;
    // SAFETY: dir and name remain live throughout the call. A successful open returns an owned fd.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK,
            0o600 as libc::c_int,
        )
    };
    if fd < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(unsafe { File::from_raw_fd(fd) })
    }
}
fn regular(dir: &File, name: &OsStr) -> io::Result<File> {
    let f = open(dir, name, libc::O_RDONLY)?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::other("expected regular file"));
    }
    Ok(f)
}
pub(super) fn rollout(home: &Path, path: &Path, id: &str) -> io::Result<Vec<u8>> {
    let source = rollout_file(home,path)?;
    let mut bytes = Vec::new();
        let before = source.metadata()?;
        (&source).take(before.len()).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != before.len()
            || source.metadata()?.modified()? != before.modified()?
        {
            return Err(io::Error::other("rollout changed during snapshot"));
        }
        let meta: Value =
            serde_json::from_slice(bytes.split(|b| *b == b'\n').next().unwrap_or_default())?;
        if meta["type"] != "session_meta" || meta["payload"]["id"] != id {
            return Err(io::Error::other("rollout identity mismatch"));
        }
    Ok(bytes)
}

/// Read a bounded tail for listing, after verifying the first record's native identity.
pub(super) fn rollout_tail(home: &Path, path: &Path, id: &str) -> io::Result<Vec<u8>> {
    let mut file = rollout_file(home,path)?;
    let mut first = Vec::new();
    std::io::BufReader::new((&file).take(256 * 1024)).read_until(b'\n', &mut first)?;
    let meta: Value = serde_json::from_slice(&first)?;
    if meta["type"] != "session_meta" || meta["payload"]["id"] != id {
        return Err(io::Error::other("rollout identity mismatch"));
    }
    let end = file.metadata()?.len();
    let start = end.saturating_sub(128 * 1024);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(end-start).read_to_end(&mut bytes)?;
    Ok(bytes)
}
fn rollout_file(home: &Path,path: &Path) -> io::Result<File> {
    let rel = path.strip_prefix(home).map_err(io::Error::other)?;
    if !(rel.starts_with("sessions") || rel.starts_with("archived_sessions")) {
        return Err(io::Error::other("outside rollout directory"));
    }
    let mut dir = File::open(home)?;
    let mut parts = rel.components().peekable();
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(io::Error::other("invalid rollout path"));
        };
        if parts.peek().is_some() {
            dir = open(&dir, name, libc::O_DIRECTORY)?;
            continue;
        }
        return regular(&dir, name);
    }
    Err(io::Error::other("missing rollout"))
}
fn subdir(dir: &File, name: &str) -> io::Result<File> {
    let c = CString::new(name)?;
    if unsafe { libc::mkdirat(dir.as_raw_fd(), c.as_ptr(), 0o700) } < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::AlreadyExists {
            return Err(e);
        }
    }
    open(dir, OsStr::new(name), libc::O_DIRECTORY)
}
fn publish(dir: &File, name: &str, data: &[u8]) -> io::Result<()> {
    match regular(dir, OsStr::new(name)) {
        Ok(mut f) => {
            if f.metadata()?.len() == data.len() as u64 {
                let mut old = Vec::new();
                f.read_to_end(&mut old)?;
                if old == data {
                    return Ok(());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let temp = format!(
        ".{}.{}.tmp",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    );
    let mut f = open(
        dir,
        OsStr::new(&temp),
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
    )?;
    let tmp = CString::new(temp)?;
    let dst = CString::new(name)?;
    let result = (|| {
        f.write_all(data)?;
        f.sync_all()?;
        if unsafe { libc::renameat(dir.as_raw_fd(), tmp.as_ptr(), dir.as_raw_fd(), dst.as_ptr()) }
            < 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if result.is_err() {
        unsafe { libc::unlinkat(dir.as_raw_fd(), tmp.as_ptr(), 0) };
    }
    result
}
pub(super) struct Archive<'a> {
    pub workspace: &'a Path,
    pub harness: &'a str,
    pub host: &'a str,
    pub id: &'a str,
    pub session_ref: &'a str,
}
pub(super) fn validate(options: &ExportOptions) -> Result<usize, &'static str> {
    let budget = options.max_tokens.unwrap_or(1500);
    if !(512..=8192).contains(&budget) {
        return Err("invalid_token_budget");
    }
    if options.query.as_ref().is_some_and(|q| q.len() > 4096) {
        return Err("invalid_query");
    }
    Ok(budget)
}
impl Archive<'_> {
    pub fn save(
        &self,
        bytes: &[u8],
        raw: &Value,
        status: &str,
        options: &ExportOptions,
    ) -> Result<Value, &'static str> {
        let budget = validate(options)?;
        if options.observation_only {
            return Ok(super::transcript_digest::observation(bytes, raw, status));
        }
        let root = self.workspace;
        if !root.is_absolute() {
            return Err("workspace_unavailable");
        }
        let harness = stem(self.harness);
        let file = stem(self.id);
        let directory = root.join(".agent-herder/transcripts").join(&harness);
        let name = format!("{file}.jsonl");
        let manifest = format!("{file}.manifest.json");
        let path = directory.join(&name);
        let sha = hash(bytes);
        let entry = json!({"harness":self.harness,"sessionId":self.id,"path":path,"sha256":sha,"source":raw["source"],"complete":raw["complete"],"timestampCoverage":raw["timestampCoverage"],"limitations":raw.get("limitations").cloned().unwrap_or(json!([]))});
        let persisted = (|| -> io::Result<()> {
            let mut dir = File::open("/")?;
            for component in root.components() {
                match component {
                    Component::RootDir => {}
                    Component::Normal(name) => dir = open(&dir, name, libc::O_DIRECTORY)?,
                    _ => return Err(io::Error::other("invalid workspace path")),
                }
            }
            for part in [".agent-herder", "transcripts", &harness] {
                dir = subdir(&dir, part)?
            }
            if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX) } < 0 {
                return Err(io::Error::last_os_error());
            }
            publish(&dir, &name, bytes)?;
            let modified = regular(&dir, OsStr::new(&name))?.metadata()?.modified()?;
            let modified = chrono::DateTime::<chrono::Utc>::from(modified).to_rfc3339();
            let manifest_data = json!({"format":"agent-herder-transcript-manifest-v1","workspaceRoot":root,"target":entry,"exported":[entry],"excluded":[],"modifiedAt":modified,"lineage":raw["lineage"]});
            publish(&dir, &manifest, &serde_json::to_vec_pretty(&manifest_data)?)?;
            dir.sync_all()
        })();
        persisted.map_err(|_| "archive_write_failed")?;
        let count = bytes.split_inclusive(|b| *b == b'\n').count();
        let quoted = format!("'{}'", path.display().to_string().replace('\'', "'\"'\"'"));
        let target = std::env::var("HERDER_GPTADMIN_FILE_TARGET")
            .unwrap_or_else(|_| format!("file:{}", self.host));
        let js_target = json!(target);
        let js_path = json!(path);
        let js_hash = json!(sha);
        // Only the hub can issue a caller-scoped content source or operation id.
        let code = format!(
            "const start=1,end=20;const r=await file({js_target}).read({js_path},{{start_line:start,end_line:end,max_bytes:8192}});if(!r.text_exact||r.source_sha256!=={js_hash})throw Error('snapshot changed');return await mcp.content.index(r.text,{{target:{js_target},tool:'file_editor',name:{js_path}}});"
        );
        let handle = json!({"host":self.host,"path":path,"ref":{"tool":"exec","arguments":{"code":code}},"manifestPath":directory.join(manifest),"byteSize":bytes.len(),"lineCount":count,"sha256":sha,"hints":{"read":format!("sed -n '1,20p' -- {quoted}"),"search":format!("rg -n -- 'PATTERN' {quoted}")}});
        if options.inline && !inline_allowed(bytes.len()) {
            return Ok(
                json!({"code":"inline_limit_exceeded","limitBytes":INLINE_CAP,"handle":handle}),
            );
        }
        let mut result = json!({"format":"native","session_ref":self.session_ref,"handle":handle,"digest":digest(&parse_document(bytes,raw["source"]["format"].as_str().unwrap_or("")),status,raw["currentTask"].as_str(),options.query.as_deref().unwrap_or(""),budget),"complete":entry["complete"],"source":entry["source"],"timestampCoverage":entry["timestampCoverage"],"limitations":entry["limitations"]});
        if options.inline {
            result["bytes_base64"] = json!(STANDARD.encode(bytes));
            result["encoding"] = json!("base64")
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_stems_and_inline_boundary() {
        for (raw, plain) in [
            ("x.y", true),
            ("s-1", true),
            ("../outside", false),
            ("русский", false),
            ("..", false),
            ("", false),
        ] {
            let name = stem(raw);
            assert_eq!(name == raw, plain);
            assert_eq!(Path::new(&name).components().count(), 1);
            assert_ne!(name, "..");
        }
        for (size, allowed) in [(0, true), (8192, true), (8193, false)] {
            assert_eq!(inline_allowed(size), allowed);
        }
    }
}
