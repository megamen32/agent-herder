use super::{Error, Owner, error};
use herder::application::switched_off::SwitchedOff;
use axum::{Json, extract::State, http::StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(super) fn path(home: &Path) -> PathBuf {
    env::var_os("AGENT_HERDER_RUNTIME_SETTINGS_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            env::var_os("AGENT_HERDER_AUTOPILOT_STATE_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".local/state/agent-herder/autopilot-live"))
                .join("harness-runtime-settings.json")
        })
}
#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Entry {
    #[serde(skip_serializing_if = "Option::is_none")]
    polling_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_polling_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hooks_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prewarm_limit: Option<u8>,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Document {
    version: u8,
    polling_enabled: bool,
    #[serde(default)]
    release_occupancy_enabled: bool,
    harnesses: BTreeMap<String, Entry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changed_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// Sections owned by other writers (the `autopilot` section) survive a read-modify-write.
    #[serde(flatten)]
    other: BTreeMap<String, Value>,
}
fn unavailable() -> Error {
    error(
        StatusCode::SERVICE_UNAVAILABLE,
        "runtime_settings_unavailable",
    )
}
fn invalid() -> Error {
    error(StatusCode::BAD_REQUEST, "invalid_runtime_settings")
}
fn read(path: &Path) -> Result<Document, Error> {
    let bytes = match fs::read(path) {
        Ok(v) => v,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Document {
                version: 1,
                polling_enabled: true,
                release_occupancy_enabled: false,
                harnesses: BTreeMap::new(),
                changed_at: None,
                changed_by: None,
                reason: None,
                other: BTreeMap::new(),
            });
        }
        Err(_) => return Err(unavailable()),
    };
    let doc: Document = serde_json::from_slice(&bytes).map_err(|_| unavailable())?;
    if doc.version != 1
        || doc
            .harnesses
            .values()
            .any(|e| e.prewarm_limit.is_some_and(|n| n > 100))
    {
        return Err(unavailable());
    }
    Ok(doc)
}
/// Pure: the read view of the settings document. The `autopilot` section keeps its shape, but the
/// account names and Claude callback addresses are replaced by flags that say whether they are set.
/// Only this read view is redacted: writes never take the section (`update` keeps it as stored),
/// so a client cannot round-trip the redacted values into the document.
pub(super) fn redact_view(mut view: Value) -> Value {
    if let Some(accounts) = view
        .get_mut("autopilot")
        .and_then(|section| section.get_mut("accounts"))
        .and_then(Value::as_array_mut)
    {
        for account in accounts.iter_mut() {
            *account = redact_account(account);
        }
    }
    view
}

fn redact_account(entry: &Value) -> Value {
    let Some(object) = entry.as_object() else {
        return entry.clone();
    };
    let set = |key: &str| object.get(key).is_some_and(|value| !value.is_null());
    let mut kept = object.clone();
    kept.remove("account");
    kept.remove("callback");
    kept.insert("accountConfigured".into(), json!(set("account")));
    kept.insert("callbackConfigured".into(), json!(set("callback")));
    Value::Object(kept)
}

async fn view(owner: &Owner, doc: Document) -> Json<Value> {
    let inventory = owner.instances().await;
    let adapters = super::adapter_listing::harness_declarations(
        inventory.as_deref().unwrap_or_default(),
    );
    let mut ids: BTreeSet<_> = doc.harnesses.keys().cloned().collect();
    ids.extend(adapters.keys().map(|id| (*id).to_owned()));
    let default_limit = env::var("AGENT_HERDER_BROWSER_CHAT_PREWARM_LIMIT")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(100)
        .min(100) as u8;
    let mut v = redact_view(json!(doc));
    let rows:Vec<_>=ids.into_iter().map(|id|{
        let default=Entry::default();
        let e=doc.harnesses.get(&id).unwrap_or(&default);
        let availability = adapters.get(id.as_str()).map(|(status, _)| *status);
        json!({"id":id,"name":id,"availability":availability,"pollingEnabled":e.polling_enabled.unwrap_or(doc.polling_enabled),"pollingOverride":e.polling_enabled,"hooksEnabled":e.hooks_enabled.unwrap_or(true),"hooksOverride":e.hooks_enabled,"promptPollingEnabled":e.prompt_polling_enabled.unwrap_or(true),"promptPollingOverride":e.prompt_polling_enabled,"prewarmLimit":e.prewarm_limit.unwrap_or(default_limit),"prewarmLimitOverride":e.prewarm_limit})
    }).collect();
    v["harnesses"] = json!(rows);
    v["ok"] = json!(true);
    v["inventoryAvailable"] = json!(inventory.is_ok());
    Json(v)
}
pub(super) async fn get(State(owner): State<Owner>) -> Result<Json<Value>, Error> {
    Ok(view(&owner, read(&owner.runtime)?).await)
}
fn update(
    path: &Path,
    host: &str,
    query: &std::collections::HashMap<String, String>,
    patch: &Value,
) -> Result<Document, Error> {
    super::require_local(host, query, patch)?;
    let parent = path.parent().ok_or_else(unavailable)?;
    fs::create_dir_all(parent).map_err(|_| unavailable())?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path.with_extension("operator.lock"))
        .map_err(|_| unavailable())?;
    lock.lock().map_err(|_| unavailable())?;
    let before = read(path)?;
    let mut after = json!(before);
    let fields = patch.as_object().ok_or_else(invalid)?;
    for key in ["pollingEnabled", "releaseOccupancyEnabled"] {
        if let Some(v) = fields.get(key) {
            after[key] = json!(v.as_bool().ok_or_else(invalid)?);
        }
    }
    if let Some(mail) = fields.get("mail") {
        let patch = mail.as_object().ok_or_else(invalid)?;
        let mut current = after.get("mail").and_then(Value::as_object).cloned().unwrap_or_default();
        if let Some(judge) = patch.get("judge") {
            if judge.is_null() {
                current.remove("judge");
            } else {
                if !judge.is_object() { return Err(invalid()); }
                current.insert("judge".into(), judge.clone());
            }
        }
        let merged = Value::Object(current);
        let fallback = herder::application::coordination::first_answer::parse(&merged)
            .ok()
            .flatten()
            .map(|first| first.models)
            .unwrap_or_default();
        if herder::application::coordination::first_answer::parse_judge(
            &merged,
            &fallback,
            90,
        ).is_err() {
            return Err(invalid());
        }
        after["mail"] = merged;
    }
    if let Some(h) = fields.get("harnesses") {
        for (id, entry) in h.as_object().ok_or_else(invalid)? {
            if id.len() > 64
                || !id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            {
                return Err(invalid());
            }
            let mut e = after["harnesses"][id]
                .as_object()
                .cloned()
                .unwrap_or_default();
            for (k, v) in entry.as_object().ok_or_else(invalid)? {
                if !matches!(
                    k.as_str(),
                    "pollingEnabled" | "promptPollingEnabled" | "hooksEnabled" | "prewarmLimit"
                ) {
                    return Err(invalid());
                }
                if v.is_null() {
                    e.remove(k);
                } else {
                    if !(if k == "prewarmLimit" {
                        v.as_u64().is_some_and(|n| n <= 100)
                    } else {
                        v.is_boolean()
                    }) {
                        return Err(invalid());
                    }
                    e.insert(k.clone(), v.clone());
                }
            }
            if e.is_empty() {
                after["harnesses"].as_object_mut().unwrap().remove(id);
            } else {
                after["harnesses"][id] = Value::Object(e);
            }
        }
    }
    if let Some(off) = fields.get("off") {
        // Only the two lists as the site may write them; nothing else of the document moves.
        after["off"] = SwitchedOff::checked(off).ok_or_else(invalid)?.to_value();
    }
    let at: chrono::DateTime<chrono::Utc> = SystemTime::now().into();
    after["changedAt"] = json!(at.to_rfc3339());
    after["changedBy"] = json!("owner");
    after.as_object_mut().unwrap().remove("reason");
    if let Some(reason) = patch["reason"].as_str().filter(|s| !s.is_empty()) {
        after["reason"] = json!(reason);
    }
    let doc: Document = serde_json::from_value(after).map_err(|_| invalid())?;
    let tmp = path.with_extension(format!("operator-{}.tmp", std::process::id()));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|_| unavailable())?;
    let result = writeln!(f, "{}", json!(doc))
        .and_then(|_| f.sync_all())
        .and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
        return Err(unavailable());
    }
    if let Ok(mut log) = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path.with_extension("audit.jsonl"))
    {
        let _ = writeln!(
            log,
            "{}",
            json!({"at":doc.changed_at,"by":"owner","before":before,"after":doc,"reason":doc.reason})
        );
    }
    Ok(doc)
}
pub(super) async fn set(
    State(owner): State<Owner>,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
    Json(patch): Json<Value>,
) -> Result<Json<Value>, Error> {
    let path = owner.runtime.clone();
    let host = owner.host.clone();
    let doc = tokio::task::spawn_blocking(move || update(&path, &host, &query, &patch))
        .await
        .map_err(|_| unavailable())??;
    Ok(view(&owner, doc).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn autopilot_view_redacts_account_and_callback_only() {
        let doc = json!({
            "version": 1,
            "autopilot": {
                "enabled": true,
                "accounts": [
                    {"profile": "maha", "account": "acct-secret", "worker": "w", "summarizer": "s", "leader": "l", "callback": "thread-secret"},
                    {"profile": "pro100", "account": "acct-2", "worker": "w2", "summarizer": "s2", "leader": "l2"},
                    "not an object"
                ]
            },
            "pollingEnabled": true
        });
        let view = redact_view(doc);
        let text = view.to_string();
        assert!(!text.contains("acct-secret") && !text.contains("thread-secret") && !text.contains("acct-2"));
        assert_eq!(view["autopilot"]["enabled"], json!(true));
        assert_eq!(view["autopilot"]["accounts"][0]["profile"], json!("maha"));
        assert_eq!(view["autopilot"]["accounts"][0]["accountConfigured"], json!(true));
        assert_eq!(view["autopilot"]["accounts"][0]["callbackConfigured"], json!(true));
        assert_eq!(view["autopilot"]["accounts"][1]["callbackConfigured"], json!(false));
        assert_eq!(view["autopilot"]["accounts"][2], json!("not an object"));
        assert_eq!(view["pollingEnabled"], json!(true));
    }

    #[test]
    fn autopilot_view_without_section_is_unchanged() {
        for doc in [json!({"version": 1}), json!({"autopilot": "text"})] {
            assert_eq!(redact_view(doc.clone()), doc);
        }
    }

    #[test]
    fn a_switch_is_kept_as_the_site_wrote_it_and_nothing_else_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("harness-runtime-settings.json");
        let off = json!({"accounts": ["claude:.claude-web", "codex:maha"], "instances": ["claude-code-local"]});
        assert!(update(&path, "local", &HashMap::new(), &json!({"off": off})).is_ok());
        let stored: Document = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(stored.other["off"], off);
        assert_eq!(redact_view(json!(stored))["off"], off);
        let before = fs::read(&path).unwrap();
        for wrong in [
            json!({"off": {"accounts": "maha"}}),
            json!({"off": {"accounts": ["a", "a"], "instances": []}}),
            json!({"off": {"instances": ["x"], "robots": []}}),
            json!({"off": {"accounts": [" padded"], "instances": []}}),
        ] {
            assert!(matches!(update(&path, "local", &HashMap::new(), &wrong), Err((StatusCode::BAD_REQUEST, _))), "{wrong}");
            assert_eq!(fs::read(&path).unwrap(), before);
        }
    }
    #[test]
    fn remote_runtime_request_leaves_local_settings_and_audit_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("harness-runtime-settings.json");
        let audit = path.with_extension("audit.jsonl");
        let local = json!({"hostId":"local","releaseOccupancyEnabled":true});
        assert!(update(&path, "local", &HashMap::new(), &local).is_ok());
        let before = (fs::read(&path).unwrap(), fs::read(&audit).unwrap());
        for (query, patch) in [
            (
                HashMap::new(),
                json!({"hostId":"remote","releaseOccupancyEnabled":false}),
            ),
            (
                HashMap::from([("hostId".to_string(), "remote".to_string())]),
                json!({"hostId":"local","releaseOccupancyEnabled":false}),
            ),
        ] {
            assert!(matches!(
                update(&path, "local", &query, &patch),
                Err((StatusCode::CONFLICT, _))
            ));
            assert_eq!(
                (fs::read(&path).unwrap(), fs::read(&audit).unwrap()),
                before
            );
        }
    }
}
