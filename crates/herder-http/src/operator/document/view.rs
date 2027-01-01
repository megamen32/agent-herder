use super::{Result, storage, store::*};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
pub(super) const COMMON: [&str; 7] = [
    "NOTIFY_CENTER_EVENT_URL",
    "NOTIFY_CENTER_PROJECT",
    "NOTIFY_CENTER_RECIPIENT",
    "NOTIFY_CENTER_TOKEN",
    "NOTICEPLACE_HEALTH_LAUNCH_TOKEN",
    "AGENT_HERDER_UNFINISHED_JUDGE_REASONING_EFFORT",
    "AGENT_HERDER_RESUME_AFTER_STARTUP_HOLD",
];
pub(super) fn summary(v: Option<&Value>, private: bool) -> Value {
    let mut out = json!({"present":v.is_some()});
    if private {
        let value = v.and_then(Value::as_str).unwrap_or("");
        out["configured"] = json!(!value.is_empty());
        if !value.is_empty() {
            out["fingerprint"] = json!(fingerprint(value))
        }
    } else if let Some(v) = v {
        out["value"] = Value::String(
            v.as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| redact(v).to_string()),
        )
    }
    out
}
pub(super) fn profiles() -> Value {
    json!([
    {"id":"profile/codex","humanName":"Профиль Codex","action":"Среда codex с моделью по умолчанию.","scope":{"kind":"mesh"},"harness":"codex","model":"gpt-5.6-sol"},
    {"id":"profile/opencode","humanName":"Профиль OpenCode","action":"Среда opencode через нативный маршрут OCX.","scope":{"kind":"mesh"},"harness":"opencode","model":"opencodex/gpt-6-luna"}])
}

#[cfg(test)]
mod tests {
    use super::profiles;

    #[test]
    fn shipped_opencode_profile_uses_native_ocx() {
        let profiles = profiles();
        let opencode = profiles
            .as_array()
            .unwrap()
            .iter()
            .find(|profile| profile["id"] == "profile/opencode")
            .unwrap();
        assert_eq!(opencode["model"], "opencodex/gpt-6-luna");
    }
}
pub(super) fn redact_row(r: &mut Value) {
    let private = r["kind"] == "secret" || secret(r["key"].as_str().unwrap_or(""));
    for side in ["before", "after"] {
        if let Some(m) = r[side].as_object_mut() {
            if private {
                m.retain(|k, _| matches!(k.as_str(), "present" | "configured" | "fingerprint"));
            } else if let Some(s) = m.get("value").and_then(Value::as_str)
                && let Ok(v) = serde_json::from_str::<Value>(s)
                && (v.is_object() || v.is_array())
            {
                m.insert("value".into(), json!(redact(&v).to_string()));
            }
        }
    }
}
impl Document {
    pub fn audit(&self, limit: usize) -> Result<Vec<Value>> {
        let mut rows: Vec<Value> = self
            .raw(AUDIT)
            .unwrap_or("")
            .lines()
            .rev()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .filter(Value::is_object)
            .take(limit)
            .collect();
        rows.reverse();
        for r in &mut rows {
            redact_row(r);
        }
        Ok(rows)
    }
    pub fn vault(&self) -> Result<Value> {
        let mut v = self.json(
            VAULT,
            json!({"version":1,"previous":{},"local":{},"secrets":{}}),
        )?;
        let map = v.as_object_mut().ok_or_else(storage)?;
        for field in ["secrets", "previous", "local"] {
            if !map.entry(field).or_insert_with(|| json!({})).is_object() {
                return Err(storage());
            }
        }
        map.entry("version").or_insert(json!(1));
        Ok(v)
    }
    pub fn env(&self) -> BTreeMap<String, Value> {
        self.raw(ENV)
            .unwrap_or("")
            .lines()
            .filter_map(env_line)
            .map(|(k, v)| (k.to_owned(), json!(v)))
            .collect()
    }
    pub fn effective(
        &self,
        key: &str,
        env: &BTreeMap<String, Value>,
        vault: &Value,
    ) -> Option<Value> {
        if secret(key) {
            vault["secrets"].get(key).cloned().or_else(|| {
                env.get(key)
                    .filter(|v| !v.as_str().is_some_and(is_marker))
                    .cloned()
            })
        } else {
            env.get(key).cloned()
        }
    }
    pub fn view(&self) -> Result<Value> {
        let audit = self.audit(500)?;
        let mut parts: Vec<String> = [ENV, NODE, PROFILES, PROJECTS, META]
            .iter()
            .map(|p| self.raw(p).unwrap_or("").into())
            .collect();
        parts.push(
            audit
                .iter()
                .map(|r| {
                    format!(
                        "{}:{}",
                        r["id"].as_str().unwrap_or("undefined"),
                        r["at"].as_str().unwrap_or("undefined")
                    )
                })
                .collect::<Vec<_>>()
                .join(","),
        );
        let etag = fingerprint(&parts.join("\0"));
        let env = self.env();
        let vault = self.vault()?;
        let node = redact(&self.json(NODE, Value::Null)?);
        let profiles = redact(&self.json(PROFILES, profiles())?);
        let projects = redact(&self.json(PROJECTS, json!([]))?);
        let meta = self.json(META, json!({}))?;
        let mut values = json!({});
        let mut records = vec![];
        let mut secrets = vec![];
        let stamp = now();
        let mut record = |entity: &str,
                          key: &str,
                          value: Value,
                          fp: &Value,
                          present: bool,
                          applied: bool,
                          path: &str| {
            let matches: Vec<_> = audit
                .iter()
                .filter(|a| a["entity"] == entity && a["key"] == key)
                .collect();
            let rev = matches.len() + 1;
            let last = matches.last().copied().unwrap_or(&Value::Null);
            let mut desired = json!({"value":value,"desired_revision":rev});
            if !fp.is_null() {
                desired["fingerprint"] = fp.clone();
            }
            let id = format!("{entity}/{key}");
            let (name, action, _) =
                super::catalog::describe(&id).unwrap_or((key, "Настройка продукта BezHarness.", &[]));
            records.push(json!({"id":format!("{entity}/{key}"),"humanName":name,"action":action,"scope":{"kind":"node","path":self.home.join(path)},"source":if present{"override"}else{"default"},"origin":if !present{"default"}else if last.is_null(){"file"}else{"explicit"},"code_revision":node["sourceSha"].as_str().unwrap_or("unknown"),"desired":desired,"confirmed":{"applied_revision":applied.then_some(rev),"state":if applied{"Применено"}else{"Записано"},"appliedAt":applied.then_some(&stamp),"applyMode":if applied{"сразу"}else{"после перезапуска"},"requiresRestart":!applied},"changedBy":last["actor"],"changedAt":last["at"],"rollbackRef":last["historyId"]}));
        };
        let keys: BTreeSet<&str> = COMMON[..5]
            .iter()
            .copied()
            .chain(env.keys().map(String::as_str))
            .chain(
                vault["secrets"]
                    .as_object()
                    .into_iter()
                    .flat_map(|m| m.keys().map(String::as_str)),
            )
            .chain(["AGENT_HERDER_CHAT_INTRO_TOKEN", "BUILD_LEASE_ENABLED"])
            .collect();
        for k in keys {
            let v = self.effective(k, &env, &vault);
            let private = secret(k);
            let mut s = summary(v.as_ref(), private);
            s["kind"] = json!(if private { "secret" } else { "value" });
            let applied = k == "BUILD_LEASE_ENABLED" || v.is_none()
                || std::env::var(k).ok().as_deref() == v.as_ref().and_then(Value::as_str);
            record(
                "herder.env",
                k,
                s["value"].clone(),
                &s["fingerprint"],
                v.is_some(),
                applied,
                ENV,
            );
            if private {
                let mut info = meta.get(k).cloned().unwrap_or(json!({}));
                if !info.is_object() {
                    return Err(storage());
                }
                info["key"] = json!(k);
                info["configured"] = s["configured"].clone();
                info["consumers"] = json!(
                    super::catalog::describe(&format!("herder.env/{k}"))
                        .map(|c| c.2)
                        .unwrap_or_default()
                );
                if !s["fingerprint"].is_null() {
                    info["fingerprint"] = s["fingerprint"].clone()
                }
                secrets.push(info);
            }
            values[k] = s;
        }
        let node_loaded = !self.pending(NODE)
            && self
                .home
                .join(NODE)
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .zip(super::STARTED.get())
                .is_some_and(|(mtime, start)| mtime <= *start);
        for (k, v) in node.as_object().into_iter().flatten() {
            record(
                "node-config",
                k,
                v.clone(),
                &Value::Null,
                true,
                node_loaded,
                NODE,
            );
        }
        for (entity, list, path) in [
            ("project", &projects, PROJECTS),
            ("profile", &profiles, PROFILES),
        ] {
            for v in list.as_array().ok_or_else(storage)? {
                if let Some(k) = v["id"].as_str() {
                    record(entity, k, v.clone(), &Value::Null, true, true, path)
                }
            }
        }
        Ok(
            json!({"ok":true,"product":"agent-herder","generatedAt":stamp,"actor":"owner","etag":etag,"records":records,"profiles":profiles,"projects":projects,"secrets":secrets,"commonSettings":{"keys":COMMON},"environment":{"entity":"herder.env","path":self.home.join(ENV),"present":self.raw(ENV).is_some(),"values":values},"fleetNode":{"entity":"node-config","path":self.home.join(NODE),"present":self.raw(NODE).is_some(),"hostId":self.host,"managedKeys":["hostId","sourceSha"],"config":node},"launchPolicy":super::super::automation::launch_policy_view(&self.home),"audit":&audit[audit.len().saturating_sub(20)..]}),
        )
    }
}
