use super::{Result, storage};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(super) const ENV: &str = ".config/agent-herder/herder.env";
pub(super) const VAULT: &str = ".config/agent-herder/secrets.json";
pub(super) const NODE: &str = ".local/share/agent-herder/fleet/node-config.json";
const STATE: &str = ".local/state/agent-herder/settings";
pub(super) const HISTORY: &str = ".local/state/agent-herder/settings/history.json";
pub(super) const AUDIT: &str = ".local/state/agent-herder/settings/audit.jsonl";
pub(super) const PROFILES: &str = ".local/state/agent-herder/settings/profiles.json";
pub(super) const PROJECTS: &str = ".local/state/agent-herder/settings/projects.json";
pub(super) const META: &str = ".local/state/agent-herder/settings/secrets.json";
pub(super) const MODEL_ADMISSION: &str = ".local/state/agent-herder/settings/model-admission.json";
const PATHS: [&str; 10] = [
    VAULT,
    ENV,
    NODE,
    PROFILES,
    PROJECTS,
    META,
    MODEL_ADMISSION,
    HISTORY,
    AUDIT,
    super::super::connection_settings::RECORD,
];

pub(super) fn fingerprint(s: &str) -> String {
    let hash = herder::application::scoped_stop::migration_quarantine::digest(s.as_bytes());
    format!("sha256:{}", &hash[..16])
}
pub(super) fn is_marker(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(|h| {
        h.len() == 16
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}
pub(super) fn secret(k: &str) -> bool {
    let k = k.to_ascii_uppercase();
    [
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "APIKEY",
        "API_KEY",
        "PRIVATE",
    ]
    .iter()
    .any(|s| k.contains(*s))
}
pub(super) fn now() -> String {
    chrono::DateTime::<chrono::Utc>::from(SystemTime::now())
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
pub(super) fn id() -> Result<String> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| storage())?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let h: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}
fn mkdir(path: &Path) -> Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(|_| storage())
}
fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)
        .and_then(|f| f.sync_all())
        .map_err(|_| storage())
}
fn write(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().ok_or_else(storage)?;
    mkdir(dir)?;
    let tmp = dir.join(format!(".settings-{}.tmp", id()?));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|_| storage())?;
    file.write_all(data)
        .and_then(|_| file.sync_all())
        .and_then(|_| fs::rename(&tmp, path))
        .map_err(|_| storage())?;
    sync_dir(dir)
}

pub(crate) struct Document {
    pub home: PathBuf,
    pub host: String,
    _lock: File,
    files: BTreeMap<&'static str, String>,
    dirty: BTreeMap<&'static str, String>,
}
impl Document {
    pub fn open(home: PathBuf, host: String) -> Result<Self> {
        let lock = super::lock_and_recover(&home).map_err(|_| storage())?;
        let mut d = Self {
            home,
            host,
            _lock: lock,
            files: BTreeMap::new(),
            dirty: BTreeMap::new(),
        };
        for p in PATHS {
            match fs::read_to_string(d.home.join(p)) {
                Ok(v) => {
                    d.files.insert(p, v);
                }
                Err(e) if e.kind() == ErrorKind::NotFound => (),
                Err(_) => return Err(storage()),
            }
        }
        Ok(d)
    }
    pub fn pending(&self, path: &str) -> bool {
        self.dirty.contains_key(path)
    }
    pub fn raw(&self, p: &str) -> Option<&str> {
        self.dirty
            .get(p)
            .or_else(|| self.files.get(p))
            .map(String::as_str)
    }
    pub fn json(&self, p: &str, default: Value) -> Result<Value> {
        self.raw(p)
            .map(|s| serde_json::from_str(s).map_err(|_| storage()))
            .unwrap_or(Ok(default))
    }
    pub fn put(&mut self, p: &'static str, v: String) {
        self.dirty.insert(p, v);
    }
    pub fn save(&mut self, p: &'static str, v: &Value) {
        self.put(p, format!("{v}\n"))
    }
    // Stage beside each authority (including the private vault), then fsync a
    // commit marker. A new reader completes interrupted renames under the lock.
    pub fn commit(&mut self) -> Result<()> {
        let mut names = vec![];
        for (p, s) in &self.dirty {
            write(&self.home.join(format!("{p}.document-stage")), s.as_bytes())?;
            names.push(p);
        }
        write(
            &self.home.join(STATE).join(".document-commit"),
            json!(names).to_string().as_bytes(),
        )?;
        Self::finish(&self.home).map_err(|_| storage())?;
        self.files.append(&mut self.dirty);
        Ok(())
    }
    pub(super) fn finish(home: &Path) -> std::io::Result<()> {
        let marker = home.join(STATE).join(".document-commit");
        let data = match fs::read(&marker) {
            Ok(v) => v,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(err) => return Err(err),
        };
        let paths: Vec<String> = serde_json::from_slice(&data)?;
        if paths.iter().any(|p| !PATHS.contains(&p.as_str())) {
            return Err(std::io::Error::other("invalid document commit marker"));
        }
        for p in PATHS {
            if paths.iter().any(|v| v == p) {
                let target = home.join(p);
                match fs::rename(home.join(format!("{p}.document-stage")), &target) {
                    Ok(()) => (),
                    Err(e) if e.kind() == ErrorKind::NotFound && target.is_file() => (),
                    Err(err) => return Err(err),
                }
                File::open(target.parent().unwrap())?.sync_all()?;
            }
        }
        fs::remove_file(&marker)?;
        File::open(marker.parent().unwrap())?.sync_all()
    }
}
pub(super) fn valid_key(k: &str) -> bool {
    k.bytes()
        .next()
        .is_some_and(|b| b == b'_' || b.is_ascii_alphabetic())
        && k.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
}
pub(super) fn env_line(line: &str) -> Option<(&str, String)> {
    let (k, v) = line.split_once('=')?;
    let k = k.trim();
    if !valid_key(k) {
        return None;
    }
    let v = v.trim();
    let mut out = String::new();
    if let Some(inner) = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        let mut chars = inner.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\\' && matches!(chars.peek(), Some('"' | '\\' | '$')) {
                out.push(chars.next()?)
            } else {
                out.push(c)
            }
        }
    } else if let Some(inner) = v.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        out = inner.replace("\\'", "'")
    } else {
        out.push_str(v)
    }
    Some((k, out))
}
pub(super) fn redact(v: &Value) -> Value {
    match v {
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), if secret(k) { Value::Null } else { redact(v) }))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(redact).collect()),
        _ => v.clone(),
    }
}
