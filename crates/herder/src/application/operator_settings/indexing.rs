//! Durable gate shared by background search index writers on this owner.
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    time::SystemTime,
};

pub fn read(path: &Path) -> Value {
    let data = match fs::read(path) {
        Ok(data) => Some(data),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return json!({"enabled":true}),
        Err(_) => None,
    };
    if let Some(doc) = data.and_then(|b| serde_json::from_slice::<Value>(&b).ok()) {
        if let Some(enabled) = doc["enabled"].as_bool() {
            let mut view = json!({"enabled":enabled});
            if let Some(at) = doc["updatedAt"].as_str() {
                view["updatedAt"] = json!(at);
            }
            return view;
        }
    }
    json!({"enabled":false,"reason":"Настройка индексации недоступна; новые записи приостановлены."})
}

pub fn set(path: &Path, enabled: bool) -> io::Result<Value> {
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(parent)?;
    let at: DateTime<Utc> = SystemTime::now().into();
    let doc = json!({"enabled":enabled,"updatedAt":at.to_rfc3339_opts(SecondsFormat::Millis,true)});
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let tmp = parent.join(format!(
        ".indexing-{}-{}.tmp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut out = options.open(&tmp)?;
    let result = writeln!(out, "{doc}").and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result.map(|()| doc)
}
