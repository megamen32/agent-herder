use super::*;
use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};
pub(super) const FILE: &str = "hooks-prohibitions.json";
pub(super) const AUDIT: &str = "hooks-prohibitions.audit.jsonl";
pub(super) const ACTIVITY: &str = "hooks-activity.json";
pub(super) fn kinds(v: &Value) -> Option<Value> {
    let a = v.as_array()?;
    if !a
        .iter()
        .all(|v| v.as_str().is_some_and(|s| KINDS.contains(&s)))
    {
        return None;
    }
    Some(json!(
        KINDS
            .iter()
            .filter(|k| a.iter().any(|v| v.as_str() == Some(**k)))
            .collect::<Vec<_>>()
    ))
}
fn defaults() -> Value {
    json!({"version":1,"hooksEnabled":false,"prohibitionsEnabled":true,"inactiveHooks":[],"disabledHooks":[],"changedBy":"owner","changedAt":"","reason":""})
}
fn parse(raw: &[u8]) -> Option<Value> {
    let v: Value = serde_json::from_slice(raw).ok()?;
    let mut s = defaults();
    if v["version"] != 1 {
        return None;
    }
    s["prohibitionsEnabled"] = json!(v["prohibitionsEnabled"].as_bool()?);
    if let Some(x) = v.get("hooksEnabled") {
        s["hooksEnabled"] = json!(x.as_bool()?)
    }
    for k in ["inactiveHooks", "disabledHooks"] {
        if let Some(x) = v.get(k) {
            s[k] = kinds(x)?
        }
    }
    for k in ["changedBy", "changedAt", "reason"] {
        if let Some(x) = v[k].as_str().filter(|s| k != "changedBy" || !s.is_empty()) {
            s[k] = json!(x)
        }
    }
    Some(s)
}
pub(in crate::operator) fn state(dir: &Path) -> (Value, Option<&'static str>) {
    match fs::read(dir.join(FILE)) {
        Ok(raw) => parse(&raw)
            .map(|s| (s, None))
            .unwrap_or_else(|| (defaults(), Some("Файл состояния запретов хуков повреждён"))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (defaults(), None),
        Err(_) => (defaults(), Some("Файл состояния запретов хуков недоступен")),
    }
}
pub(super) fn etag(s: &Value) -> String {
    let mut fields = Vec::new();
    for key in [
        "hooksEnabled",
        "prohibitionsEnabled",
        "disabledHooks",
        "inactiveHooks",
        "changedAt",
        "changedBy",
    ] {
        let mut v = s[key].clone();
        if let Some(a) = v.as_array_mut() {
            a.sort_by(|a, b| a.as_str().cmp(&b.as_str()))
        }
        fields.push(format!("\"{key}\":{v}"))
    }
    let hash = herder::application::scoped_stop::migration_quarantine::digest(
        format!("{{{}}}", fields.join(",")).as_bytes(),
    );
    format!("\"{}\"", &hash[..32])
}
pub(super) fn directory(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
}
pub(super) fn save(dir: &Path, name: &str, v: &Value) -> io::Result<()> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    directory(dir)?;
    let path = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut f = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&path)?;
    let result = (|| {
        writeln!(f, "{v}")?;
        f.sync_all()?;
        fs::rename(&path, dir.join(name))
    })();
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}
pub(super) struct Lock(PathBuf);
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}
pub(super) async fn lock(dir: &Path) -> io::Result<Lock> {
    directory(dir)?;
    let path = dir.join("hooks-prohibitions.json.lock.lock");
    for i in 0..=20 {
        match fs::create_dir(&path) {
            Ok(()) => return Ok(Lock(path)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && i < 20 => {
                tokio::time::sleep(Duration::from_millis(50)).await
            }
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}
pub(super) fn append(dir: &Path, v: &Value) {
    if let Ok(mut f) = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(dir.join(AUDIT))
    {
        let _ = f.write_all(format!("{v}\n").as_bytes());
    }
}
pub(super) fn audit(dir: &Path) -> Vec<Value> {
    let raw = fs::read_to_string(dir.join(AUDIT)).unwrap_or_default();
    let mut rows: Vec<Value> = raw
        .lines()
        .rev()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v["at"].is_string())
        .take(20)
        .collect();
    rows.reverse();
    rows
}
pub(super) fn activity(dir: &Path) -> Value {
    let raw = fs::read(dir.join(ACTIVITY))
        .ok()
        .and_then(|r| serde_json::from_slice::<Value>(&r).ok())
        .unwrap_or_default();
    let mut d = json!({"version":1,"lastFired":{},"lastRefusal":{}});
    for k in ["lastFired", "lastRefusal"] {
        if raw[k].is_object() {
            d[k] = raw[k].clone()
        }
    }
    d
}
