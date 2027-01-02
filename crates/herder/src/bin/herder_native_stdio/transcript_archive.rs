//! All descendant filesystem operations use directory descriptors and single components.
use super::transcript_digest::{digest, parse_document};
use base64::{Engine, engine::general_purpose::STANDARD};
use herder::{
    application::{
        found_keys::{map_strings, map_text_bytes},
        found_keys_hook::with_redactor,
    },
    mcp::catalog::ExportOptions,
};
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
pub(super) fn hash(bytes: &[u8]) -> String {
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
    let source = rollout_file(home, path)?;
    let mut bytes = Vec::new();
    let before = source.metadata()?;
    let mut bounded = (&source).take(before.len());
    if let Some(budget) = herder::application::session_search_budget::current() {
        let mut chunk = [0; 64 * 1024];
        loop {
            if budget.remaining().is_none() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "session search stopped"));
            }
            match bounded.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => bytes.extend_from_slice(&chunk[..n]),
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
    } else {
        bounded.read_to_end(&mut bytes)?;
    }
    if bytes.len() as u64 != before.len() || source.metadata()?.modified()? != before.modified()? {
        return Err(io::Error::other("rollout changed during snapshot"));
    }
    let meta: Value =
        serde_json::from_slice(bytes.split(|b| *b == b'\n').next().unwrap_or_default())?;
    if meta["type"] != "session_meta" || meta["payload"]["id"] != id {
        return Err(io::Error::other("rollout identity mismatch"));
    }
    Ok(bytes)
}

#[cfg(test)]
thread_local! {static TAIL_READS: std::cell::Cell<usize> = const {std::cell::Cell::new(0)};}

pub(super) fn rollout_summary(home: &Path, path: &Path, id: &str) -> io::Result<Value> {
    use std::{
        collections::HashMap,
        os::unix::fs::MetadataExt,
        path::PathBuf,
        sync::{LazyLock, Mutex},
    };
    type Stamp = (u64, u64, u64, std::time::SystemTime, i64, i64);
    type Cache = HashMap<PathBuf, (String, Stamp, Value)>;
    static CACHE: LazyLock<Mutex<Cache>> = LazyLock::new(Default::default);
    let file = rollout_file(home, path)?;
    let meta = file.metadata()?;
    let stamp = (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.modified()?,
        meta.ctime(),
        meta.ctime_nsec(),
    );
    if let Ok(cache) = CACHE.lock()
        && let Some((owner, version, summary)) = cache.get(path)
        && owner == id
        && *version == stamp
    {
        return Ok(summary.clone());
    }
    let (_, records) = read_tail(file, id)?;
    // Runtime and model fallback are merged from the current row by listing.
    let summary = super::transcript_digest::observe_records(&records, &Value::Null, "unknown");
    if let Ok(mut cache) = CACHE.lock() {
        if cache.len() >= 4096 && !cache.contains_key(path) {
            cache.clear();
        }
        cache.insert(path.to_owned(), (id.to_owned(), stamp, summary.clone()));
    }
    Ok(summary)
}

#[cfg(test)]
fn rollout_tail(home: &Path, path: &Path, id: &str) -> io::Result<Vec<u8>> {
    read_tail(rollout_file(home, path)?, id).map(|(bytes, _)| bytes)
}

/// Read a bounded tail for listing, after verifying the first record's native identity.
/// The window grows in bounded steps until it reaches the turn's last boundary
/// event: a fixed 128 KiB tail cannot tell an open turn from a finished one when
/// the turn itself is longer than the window.
fn read_tail(mut file: File, id: &str) -> io::Result<(Vec<u8>, super::transcript_digest::Records)> {
    #[cfg(test)]
    TAIL_READS.set(TAIL_READS.get() + 1);
    let mut first = Vec::new();
    std::io::BufReader::new((&file).take(256 * 1024)).read_until(b'\n', &mut first)?;
    let meta: Value = serde_json::from_slice(&first)?;
    if meta["type"] != "session_meta" || meta["payload"]["id"] != id {
        return Err(io::Error::other("rollout identity mismatch"));
    }
    let end = file.metadata()?.len();
    for window in [128usize, 512, 2048, 8192] {
        let window = window * 1024;
        let start = end.saturating_sub(window as u64);
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = Vec::new();
        (&file).take(end - start).read_to_end(&mut bytes)?;
        // A window that starts mid-line keeps that partial line out of parsing.
        if start > 0 {
            let offset = bytes.iter().position(|b| *b == b'\n').map_or(0, |i| i + 1);
            bytes.drain(..offset);
        }
        let records = super::transcript_digest::parse(&bytes);
        if start == 0 || records.boundary_seen() {
            return Ok((bytes, records));
        }
    }
    Err(io::Error::other("rollout tail has no turn boundary"))
}
fn rollout_file(home: &Path, path: &Path) -> io::Result<File> {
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
pub(super) fn open_dir(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(io::Error::other("expected an absolute directory"));
    }
    let mut dir = File::open("/")?;
    for component in path.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => dir = open(&dir, name, libc::O_DIRECTORY)?,
            _ => return Err(io::Error::other("invalid directory path")),
        }
    }
    Ok(dir)
}
pub(super) fn subdir(dir: &File, name: &str) -> io::Result<File> {
    let c = CString::new(name)?;
    if unsafe { libc::mkdirat(dir.as_raw_fd(), c.as_ptr(), 0o700) } < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::AlreadyExists {
            return Err(e);
        }
    }
    open(dir, OsStr::new(name), libc::O_DIRECTORY)
}
pub(super) fn publish(dir: &File, name: &str, data: &[u8]) -> io::Result<()> {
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
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

fn compressed_summary(archive: &Archive<'_>, bytes: &[u8], raw: &Value, status: &str) -> Value {
    let records = parse_document(bytes, raw["source"]["format"].as_str().unwrap_or(""));
    let mut summary = digest(&records, status, raw["currentTask"].as_str(), "", 8192);
    if raw["source"]["kind"] == "observed-cli-output"
        && let Ok(trace) = serde_json::from_slice::<Value>(bytes)
        && trace["schema"] == "agent-herder.hermes-cli-trace.v1"
    {
        summary["outputExcerpt"] = json!({
            "stdout": trace["stdout"].as_str().map(|text| text.chars().take(256).collect::<String>()),
            "stderr": trace["stderr"].as_str().map(|text| text.chars().take(256).collect::<String>()),
        });
    }
    json!({
        "format": "agent-herder-session-summary-v1",
        "source": {
            "harness": archive.harness,
            "host": archive.host,
            "sessionId": archive.id,
            "session_ref": archive.session_ref,
            "native": raw["source"],
            "lineage": raw["lineage"],
        },
        "complete": raw["complete"],
        "timestampCoverage": raw["timestampCoverage"],
        "summary": summary,
    })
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
        let (masked, mut metadata) = with_redactor(|redact| {
            let metadata = json!({
                "source":raw["source"],
                "currentTask":raw["currentTask"],
                "limitations":raw.get("limitations").cloned().unwrap_or(json!([])),
            });
            (map_text_bytes(bytes, redact), map_strings(&metadata, redact))
        });
        if masked.as_slice() != bytes
            && let Some(notes) = metadata["limitations"].as_array_mut()
        {
            notes.push(json!("Recognized secrets were masked in the exported snapshot."));
        }
        let bytes = masked.as_slice();
        let harness = stem(self.harness);
        let file = stem(self.id);
        let directory = root.join(".agent-herder/transcripts").join(&harness);
        let name = format!("{file}.jsonl");
        let manifest = format!("{file}.manifest.json");
        let summary_name = format!("{file}.summary.json");
        let path = directory.join(&name);
        let summary_path = directory.join(&summary_name);
        let sha = hash(bytes);
        let summary = compressed_summary(self, bytes, raw, status);
        let summary_bytes =
            serde_json::to_vec_pretty(&summary).map_err(|_| "summary_encode_failed")?;
        let summary_sha = hash(&summary_bytes);
        let entry = json!({"harness":self.harness,"sessionId":self.id,"path":path,"sha256":sha,"source":metadata["source"],"complete":raw["complete"],"timestampCoverage":raw["timestampCoverage"],"limitations":raw.get("limitations").cloned().unwrap_or(json!([])),
            "compressedCopy": {"path": summary_path, "sha256": summary_sha, "format": "agent-herder-session-summary-v1"}});

        let persisted = (|| -> io::Result<()> {
            let mut dir = open_dir(root)?;
            for part in [".agent-herder", "transcripts", &harness] {
                dir = subdir(&dir, part)?
            }
            if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX) } < 0 {
                return Err(io::Error::last_os_error());
            }
            publish(&dir, &name, bytes)?;
            publish(&dir, &summary_name, &summary_bytes)?;
            let modified = regular(&dir, OsStr::new(&name))?.metadata()?.modified()?;
            let modified = chrono::DateTime::<chrono::Utc>::from(modified).to_rfc3339();
            let manifest_data = json!({"format":"agent-herder-transcript-manifest-v1","workspaceRoot":root,"target":entry,"exported":[entry],"excluded":[],"modifiedAt":modified,"lineage":raw["lineage"],
                "compressedCopies": [{"path": summary_path, "sha256": summary_sha, "format": "agent-herder-session-summary-v1"}]});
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
        let handle = json!({"host":self.host,"path":path,"ref":{"tool":"exec","arguments":{"code":code}},"manifestPath":directory.join(manifest),"compressedCopyPath":summary_path,"compressedCopySha256":summary_sha,
            "byteSize":bytes.len(),"lineCount":count,"sha256":sha,"hints":{"read":format!("sed -n '1,20p' -- {quoted}"),"search":format!("rg -n -- 'PATTERN' {quoted} {}", shell_quote(&summary_path.display().to_string()))}});
        if options.inline && !inline_allowed(bytes.len()) {
            return Ok(
                json!({"code":"inline_limit_exceeded","limitBytes":INLINE_CAP,"handle":handle}),
            );
        }
        let mut result = json!({"format":"native","session_ref":self.session_ref,"handle":handle,"digest":digest(&parse_document(bytes,raw["source"]["format"].as_str().unwrap_or("")),status,metadata["currentTask"].as_str(),options.query.as_deref().unwrap_or(""),budget),"complete":entry["complete"],"source":entry["source"],"timestampCoverage":entry["timestampCoverage"],"limitations":entry["limitations"],"compressedCopy":entry["compressedCopy"]});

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
    fn codex_rollout_stays_inside_storage_without_following_symlinks() {
        use std::os::unix::fs::symlink;
        let home = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let sessions = home.path().join("sessions");
        std::fs::create_dir(&sessions).unwrap();
        let data = b"{\"type\":\"session_meta\",\"payload\":{\"id\":\"fixture\"}}\n";
        let good = sessions.join("good.jsonl");
        let foreign = outside.path().join("foreign.jsonl");
        std::fs::write(&good, data).unwrap();
        std::fs::write(&foreign, data).unwrap();
        let link = sessions.join("link.jsonl");
        symlink(&foreign, &link).unwrap();
        assert_eq!(rollout(home.path(), &good, "fixture").unwrap(), data);
        assert!(rollout(home.path(), &foreign, "fixture").is_err());
        assert!(rollout(home.path(), &link, "fixture").is_err());
        assert!(rollout(home.path(), &good, "different").is_err());
    }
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

    /// A rollout whose open turn started more than 128 KiB before the end.
    /// Mirrors the real shape: session_meta, task_started, then a long run of
    /// response_item records with no turn boundary inside a fixed tail.
    fn long_open_turn(id: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let home =
            std::env::temp_dir().join(format!("hx-rollout-tail-{}-{}", std::process::id(), id));
        let dir = home.join("sessions/2026/12/05");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("rollout-2026-12-05T22-00-00-{id}.jsonl"));
        let line = |row: Value| serde_json::to_string(&row).unwrap() + "\n";
        let mut text = String::new();
        text.push_str(&line(json!({"timestamp":"2026-12-05T22:00:00.000Z","type":"session_meta","payload":{"id":id}})));
        text.push_str(&line(json!({"timestamp":"2026-12-05T22:00:01.000Z","type":"event_msg","payload":{"type":"task_started"}})));
        // ~300 KiB of turn activity: the boundary sits well before a 128 KiB tail.
        let filler = "x".repeat(2048);
        for index in 0..150 {
            text.push_str(&line(json!({"timestamp":format!("2026-12-05T22:00:{:02}.000Z", 2 + index % 50),"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":filler}})));
        }
        std::fs::write(&path, text).unwrap();
        (home, path)
    }

    #[test]
    fn compressed_summary_preserves_source_and_recent_messages() {
        let archive = Archive {
            workspace: Path::new("/tmp/workspace"),
            harness: "codex",
            host: "test-host",
            id: "session-1",
            session_ref: "session-ref",
        };
        let bytes = br#"{"type":"message","payload":{"role":"user","content":"make a skill"}}
{"type":"message","payload":{"role":"assistant","content":"skill saved"}}"#;
        let raw = json!({
            "source": {"format": "jsonl", "path": "native/session-1"},
            "lineage": {"adapter": "test"},
            "complete": true,
            "timestampCoverage": "complete",
            "currentTask": "make a skill"
        });
        let summary = compressed_summary(&archive, bytes, &raw, "idle");
        assert_eq!(summary["format"], "agent-herder-session-summary-v1");
        assert_eq!(summary["source"]["harness"], "codex");
        assert_eq!(summary["source"]["native"]["path"], "native/session-1");
        assert_eq!(summary["source"]["lineage"]["adapter"], "test");
        assert_eq!(summary["summary"]["status"], "idle");
        assert_eq!(summary["summary"]["counts"]["messages"], 2);
        assert_eq!(summary["summary"]["recent"][1]["text"], "skill saved");
        assert_eq!(shell_quote("a'b"), "'a'\"'\"'b'");
    }

    #[test]
    fn compressed_summary_contains_bounded_hermes_cli_output() {
        let archive = Archive {
            workspace: Path::new("/workspace"),
            harness: "hermes",
            host: "test",
            id: "native-id",
            session_ref: "ref",
        };
        let bytes = serde_json::to_vec(&json!({
            "schema":"agent-herder.hermes-cli-trace.v1",
            "stdout":"Пр".repeat(300), "stderr":"failed"
        }))
        .unwrap();
        let raw = json!({"source":{"kind":"observed-cli-output","format":"json"}});
        let summary = compressed_summary(&archive, &bytes, &raw, "idle");
        let output = &summary["summary"]["outputExcerpt"];
        assert_eq!(output["stdout"].as_str().unwrap().chars().count(), 256);
        assert_eq!(output["stderr"], "failed");
        assert_eq!(summary["summary"]["counts"]["messages"], 0);
    }

    #[test]
    fn registered_batch_reuses_only_unchanged_rollouts() {
        let id = "0199aaaa-0000-4000-8000-000000000003";
        let (home, path) = long_open_turn(id);
        let read = || rollout_summary(&home, &path, id).unwrap();
        let first = read();
        assert_eq!(first["event"], "running");
        let count = TAIL_READS.get();
        assert_eq!(read(), first);
        assert_eq!(TAIL_READS.get(), count);
        assert!(rollout_summary(&home, &path, "other").is_err());
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap();
        writeln!(
            file,
            "{}",
            json!({"type":"event_msg","payload":{"type":"task_complete"}})
        )
        .unwrap();
        assert_eq!(read()["event"], "completed");
        std::fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn tail_grows_until_the_turn_boundary_is_visible() {
        let id = "0199aaaa-0000-4000-8000-000000000001";
        let (home, path) = long_open_turn(id);
        let tail = rollout_tail(&home, &path, id).unwrap();
        let raw = json!({"source":{"format":"jsonl"}});
        let observed = super::super::transcript_digest::observation(&tail, &raw, "unknown");
        std::fs::remove_dir_all(&home).unwrap();
        // The fixed 128 KiB tail held no boundary and reported "unknown".
        assert!(
            tail.len() > 128 * 1024,
            "window must grow past the fixed tail"
        );
        assert_eq!(observed["event"], "running");
        assert_eq!(observed["status"], "running");
        assert!(observed["finishedAt"].is_null());
    }

    #[test]
    fn finished_turn_keeps_the_last_boundary() {
        let id = "0199aaaa-0000-4000-8000-000000000002";
        let (home, path) = long_open_turn(id);
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str(&format!("{}\n", json!({"timestamp":"2026-12-05T22:30:00.000Z","type":"event_msg","payload":{"type":"task_complete"}})));
        std::fs::write(&path, text).unwrap();
        let tail = rollout_tail(&home, &path, id).unwrap();
        let raw = json!({"source":{"format":"jsonl"}});
        let observed = super::super::transcript_digest::observation(&tail, &raw, "idle");
        std::fs::remove_dir_all(&home).unwrap();
        assert_eq!(observed["event"], "completed");
        assert_eq!(observed["status"], "completed");
        // The closing event is at EOF, so the smallest window already answers.
        assert!(tail.len() <= 128 * 1024);
    }
}
