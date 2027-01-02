use super::{Context, Value, digest, json, now};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};
pub(super) const KEYS: [&str; 7] = [
    "NOTIFY_CENTER_EVENT_URL",
    "NOTIFY_CENTER_PROJECT",
    "NOTIFY_CENTER_RECIPIENT",
    "NOTIFY_CENTER_TOKEN",
    "NOTICEPLACE_HEALTH_LAUNCH_TOKEN",
    "AGENT_HERDER_UNFINISHED_JUDGE_REASONING_EFFORT",
    "AGENT_HERDER_RESUME_AFTER_STARTUP_HOLD",
];
fn secret(k: &str) -> bool {
    matches!(k, "NOTIFY_CENTER_TOKEN" | "NOTICEPLACE_HEALTH_LAUNCH_TOKEN")
}
fn marker(s: &str) -> bool {
    s.strip_prefix("sha256:")
        .is_some_and(|h| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}
fn fingerprint(s: &str) -> String {
    if marker(s) {
        s.to_owned()
    } else {
        format!("sha256:{}", &digest(s.as_bytes())[..16])
    }
}
pub(super) fn json_file(p: &Path) -> io::Result<Value> {
    serde_json::from_slice(&fs::read(p)?).map_err(io::Error::other)
}
pub(super) fn optional(p: &Path, default: Value) -> io::Result<Value> {
    match json_file(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(default),
        r => r,
    }
}
pub(super) fn policy_dir(home: &Path) -> PathBuf {
    std::env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".local/state/agent-herder/autopilot-live"))
}
fn state_file(c: &Context) -> PathBuf {
    c.home
        .join(".local/share/agent-herder/fleet/common-settings.json")
}
fn state(c: &Context) -> io::Result<Value> {
    let s = optional(
        &state_file(c),
        json!({"role":"none","optIn":false,"appliedRevision":null,"appliedAt":null,"document":null,"rollback":{},"conflicts":[]}),
    )?;
    if !s.is_object() {
        return Err(io::Error::other("invalid state"));
    }
    Ok(s)
}
pub(super) fn write(p: &Path, data: &[u8]) -> io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(p.parent().unwrap())?;
    let temp = p.with_extension(format!(
        "{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    let mut f = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&temp)?;
    let result = (|| {
        f.write_all(data)?;
        f.sync_all()?;
        fs::rename(&temp, p)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
fn env_text(p: &Path) -> io::Result<String> {
    match fs::read_to_string(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        r => r,
    }
}
fn unquote(s: &str) -> String {
    let s = s.trim();
    if s.len() < 2 {
        return s.to_owned();
    }
    if s.starts_with('\'') && s.ends_with('\'') {
        return s[1..s.len() - 1].replace("\\'", "'");
    }
    if s.starts_with('"') && s.ends_with('"') {
        let mut out = String::new();
        let mut chars = s[1..s.len() - 1].chars().peekable();
        while let Some(ch) = chars.next() {
            if ch == '\\' && matches!(chars.peek(), Some('"' | '\\' | '$')) {
                out.push(chars.next().unwrap())
            } else {
                out.push(ch)
            }
        }
        return out;
    }
    s.to_owned()
}
fn env_view(raw: &Value) -> Value {
    let mut out = json!({});
    for k in KEYS {
        let value = &raw[k];
        out[k] = if secret(k) {
            let mut v = json!({"secret":true,"value":null});
            if let Some(s) = value.as_str() {
                v["fingerprint"] = json!(fingerprint(s))
            }
            v
        } else {
            json!({"secret":false,"value":value.as_str()})
        };
    }
    out
}
pub(super) fn document(c: &Context, role: &str) -> io::Result<Value> {
    if role == "none" {
        return Ok(Value::Null);
    }
    let _document_lock = super::super::document::lock_and_recover(&c.home)?;
    if role == "member" {
        let s = state(c)?;
        let d = &s["document"];
        if d.is_null() {
            return Ok(Value::Null);
        }
        let mut out = json!({"format":d["format"],"revision":d["revision"],"createdAt":d["createdAt"],"owner":d["owner"],"environment":env_view(&d["environment"])});
        for k in ["hooks", "launchPolicy"] {
            if let Some(v) = d.get(k) {
                out[k] = v.clone()
            }
        }
        return Ok(out);
    }
    let dir = c.home.join(".config/agent-herder");
    let raw = env_text(&dir.join("herder.env"))?;
    let secrets = optional(&dir.join("secrets.json"), Value::Null)?;
    let mut environment = json!({});
    for k in KEYS {
        environment[k] = Value::Null
    }
    for line in raw.lines() {
        if let Some((k, v)) = line.split_once('=') {
            let k = k.trim();
            if KEYS.contains(&k) {
                environment[k] = json!(unquote(v))
            }
        }
    }
    for k in KEYS.into_iter().filter(|k| secret(k)) {
        if let Some(v) = secrets["secrets"][k].as_str() {
            environment[k] = json!(v)
        } else if environment[k].as_str().is_some_and(marker) {
            environment[k] = Value::Null
        }
    }
    let dir = &c.policy_dir;
    let policy = json_file(&dir.join("automation-launch-policy.json"))
        .ok()
        .filter(valid_policy);
    let hooks=json_file(&dir.join("hooks-prohibitions.json")).ok().and_then(|h|{let mut keys=h["disabledHooks"].as_array()?.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?;keys.sort();Some(json!({"disabledHooks":keys,"prohibitionsEnabled":h["prohibitionsEnabled"].as_bool()?}))});
    let mut content = json!({"environment":environment,"launchPolicy":policy,"hooks":hooks});
    content.sort_all_objects();
    let revision = format!("sha256:{}", &digest(&serde_json::to_vec(&content)?)[..32]);
    let mut id = c.identity.lock().map_err(|_| io::Error::other("lock"))?;
    if revision != id.0 {
        *id = (revision.clone(), now())
    }
    let mut doc = json!({"format":"common-settings/v1","owner":c.host,"revision":revision,"createdAt":id.1,"environment":env_view(&environment)});
    if let Some(p) = policy {
        doc["launchPolicy"] = p
    }
    if let Some(h) = hooks {
        doc["hooks"] = h
    }
    Ok(doc)
}
pub(super) fn valid_policy(p: &Value) -> bool {
    use herder::domain::adapter::valid_harness_id;
    let Some(fields) = p.as_object() else {
        return false;
    };
    if fields.keys().any(|k| {
        !matches!(
            k.as_str(),
            "version"
                | "allowedHarnesses"
                | "preferredHarness"
                | "models"
                | "fallbackModels"
                | "incidentExecution"
                | "projectRoutes"
        )
    }) {
        return false;
    }
    let Some(allowed) = p["allowedHarnesses"].as_array() else {
        return false;
    };
    let Some(preferred) = p["preferredHarness"].as_str() else {
        return false;
    };
    let Some(models) = p["models"].as_object() else {
        return false;
    };
    let mut seen = std::collections::BTreeSet::new();
    p["version"] == 1
        && valid_harness_id(preferred)
        && models.iter().all(|(k, v)| {
            valid_harness_id(k)
                && v.as_str().is_some_and(|s| {
                    !s.trim().is_empty()
                        && s.encode_utf16().count() <= 256
                        && !s.chars().any(|ch| ch.is_ascii_control())
                })
        })
        && allowed.iter().all(|v| {
            v.as_str()
                .is_some_and(|k| models.contains_key(k) && seen.insert(k))
        })
        && (allowed.is_empty() || seen.contains(preferred))
}
pub(super) fn conflicts(raw: &Value) -> Vec<Value> {
    let mut result = vec![];
    for e in raw.as_array().into_iter().flatten() {
        let Some(id) = e["id"].as_str() else { continue };
        let key = id.strip_prefix("herder.env/");
        let public = key.is_some_and(|k| KEYS.contains(&k) && !secret(k));
        let mut v = json!({"id":id,"kind":e["kind"],"detectedAt":e["detectedAt"],"commonValue":null,"localValue":null});
        for k in ["open", "restoredAt", "policyChanged", "hooksChanged"] {
            if let Some(value) = e.get(k) {
                v[k] = value.clone()
            }
        }
        for side in ["common", "local"] {
            let field = format!("{side}Value");
            if public {
                v[&field] = json!(e[&field].as_str());
            } else if key.is_some_and(secret) {
                let fp = format!("{side}Fingerprint");
                let hash = e[&field]
                    .as_str()
                    .map(fingerprint)
                    .or_else(|| e[&fp].as_str().filter(|s| marker(s)).map(str::to_owned));
                if let Some(h) = hash {
                    v[format!("{side}Secret")] = json!(true);
                    v[&fp] = json!(h);
                }
            }
        }
        result.push(v);
    }
    result
}
pub(super) fn mutate(c: &Context, opt: Option<bool>) -> io::Result<Value> {
    let _guard = c.lock.lock().map_err(|_| io::Error::other("lock"))?;
    let _document_lock = super::super::document::lock_and_recover(&c.home)?;
    let mut s = state(c)?;
    migrate_legacy(c, &mut s)?;
    if let Some(enabled) = opt {
        s["optIn"] = json!(enabled);
        write_state(c, &mut s)?;
        return Ok(Value::Null);
    }
    let dir = c.home.join(".config/agent-herder");
    let path = dir.join("herder.env");
    let secret_path = dir.join("secrets.json");
    let mut secrets = optional(
        &secret_path,
        json!({"version":1,"local":{},"previous":{},"secrets":{}}),
    )?;
    let mut changes = BTreeMap::new();
    let mut secret_changed = false;
    let mut kept = vec![];
    let time = now();
    let raw = env_text(&path)?;
    let current: BTreeMap<_, _> = raw
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(k, v)| (k.trim(), unquote(v)))
        .collect();
    for entry in s["conflicts"].as_array_mut().into_iter().flatten() {
        if entry["open"] != true {
            continue;
        }
        let Some(key) = entry["id"]
            .as_str()
            .and_then(|id| id.strip_prefix("herder.env/"))
            .filter(|k| KEYS.contains(k))
            .map(str::to_owned)
        else {
            continue;
        };
        let value = if secret(&key) {
            let Some(local) = secrets["local"][&key].as_str().map(str::to_owned) else {
                kept.push(key);
                continue;
            };
            let fp = fingerprint(&local);
            if entry["localFingerprint"]
                .as_str()
                .is_some_and(|expected| expected != fp)
            {
                kept.push(key);
                continue;
            }
            let current_secret = secrets["secrets"][&key]
                .as_str()
                .or_else(|| current.get(key.as_str()).map(String::as_str))
                .map(fingerprint);
            let expected = entry["commonFingerprint"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| entry["commonValue"].as_str().map(fingerprint));
            if current_secret != expected && current_secret.as_ref() != Some(&fp) {
                kept.push(key);
                continue;
            }
            secrets["secrets"][&key] = json!(local);
            secret_changed = true;
            Some(fp)
        } else {
            match &entry["localValue"] {
                Value::String(v) => Some(v.clone()),
                Value::Null => None,
                _ => return Err(io::Error::other("invalid rollback value")),
            }
        };
        if value
            .as_ref()
            .is_some_and(|s| s.contains(['\n', '\r', '\0']))
        {
            return Err(io::Error::other("invalid environment value"));
        }
        if !secret(&key) {
            let actual = current.get(key.as_str()).map(String::as_str);
            if actual != entry["commonValue"].as_str() && actual != value.as_deref() {
                kept.push(key);
                continue;
            }
        }
        changes.insert(key, value);
        entry["open"] = json!(false);
        entry["restoredAt"] = json!(time);
    }
    if !changes.is_empty() {
        let mut lines: Vec<String> = raw
            .lines()
            .filter(|line| {
                !line
                    .split_once('=')
                    .is_some_and(|(k, _)| changes.contains_key(k.trim()))
            })
            .map(str::to_owned)
            .collect();
        for (k, v) in &changes {
            if let Some(v) = v {
                let quoted = v
                    .replace('\\', "\\\\")
                    .replace('"', "\\\"")
                    .replace('$', "\\$");
                lines.push(format!("{k}=\"{quoted}\""))
            }
        }
        if secret_changed {
            write(&secret_path, &serde_json::to_vec_pretty(&secrets)?)?
        }
        write(&path, format!("{}\n", lines.join("\n")).as_bytes())?;
        write_state(c, &mut s)?;
    }
    let changed: Vec<_> = changes.keys().map(|k| format!("herder.env/{k}")).collect();
    Ok(
        json!({"ok":true,"hostId":c.host,"appliedAt":s["appliedAt"],"appliedRevision":s["appliedRevision"],"conflicts":conflicts(&s["conflicts"]),"changed":changed,"reason":if !kept.is_empty(){Some("Часть отклонений пропущена: текущее значение изменилось или исходный секрет недоступен.")}else if changed.is_empty(){Some("На ноде нет открытых отклонений: возвращать нечего.")}else{None}}),
    )
}
fn write_state(c: &Context, s: &mut Value) -> io::Result<()> {
    // Legacy state can contain plaintext. Never rewrite it with those bytes.
    for k in KEYS.into_iter().filter(|k| secret(k)) {
        let id = format!("herder.env/{k}");
        if let Some(v) = s["document"]["environment"][k].as_str().map(fingerprint) {
            s["document"]["environment"][k] = json!(v)
        }
        if let Some(v) = s["rollback"][&id].as_str().map(fingerprint) {
            s["rollback"][&id] = json!(v)
        }
        for e in s["conflicts"].as_array_mut().into_iter().flatten() {
            if e["id"] == id {
                for side in ["local", "common"] {
                    let field = format!("{side}Value");
                    if let Some(v) = e[&field].as_str().map(fingerprint) {
                        e[&field] = Value::Null;
                        e[format!("{side}Fingerprint")] = json!(v)
                    }
                }
            }
        }
    }
    write(&state_file(c), &serde_json::to_vec_pretty(s)?)
}

fn migrate_legacy(c: &Context, s: &mut Value) -> io::Result<()> {
    let path = c.home.join(".config/agent-herder/secrets.json");
    let mut vault = optional(
        &path,
        json!({"version":1,"secrets":{},"local":{},"previous":{}}),
    )?;
    let mut dirty = false;
    for k in KEYS.into_iter().filter(|k| secret(k)) {
        let id = format!("herder.env/{k}");
        let local = s["conflicts"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .filter(|e| e["id"] == id)
            .find_map(|e| e["localValue"].as_str().filter(|s| !marker(s)))
            .or_else(|| s["rollback"][&id].as_str().filter(|s| !marker(s)));
        for (slot, value) in [
            ("local", local),
            (
                "secrets",
                s["document"]["environment"][k]
                    .as_str()
                    .filter(|s| !marker(s)),
            ),
        ] {
            if let Some(v) = value {
                if vault[slot][k]
                    .as_str()
                    .is_some_and(|existing| existing != v)
                {
                    return Err(io::Error::other("legacy secret conflict"));
                }
                vault[slot][k] = json!(v);
                dirty = true;
            }
        }
    }
    if dirty {
        write(&path, &serde_json::to_vec_pretty(&vault)?)?;
        write_state(c, s)?
    }
    Ok(())
}

#[test]
fn synchronized_policy_keeps_configured_adapter_ids() {
    let policy = |id: &str| json!({"version":1,"allowedHarnesses":[id],"preferredHarness":id,
        "models":{(id):"fixture/model"}});
    assert!(valid_policy(&policy("fixture-adapter")));
    assert!(!valid_policy(&policy("../escape")));
}
