use super::{
    Result, bad, storage,
    store::*,
    view::{profiles, summary},
};
use serde_json::{Value, json};

fn entries(v: &Value) -> Result<Vec<(&String, &Value)>> {
    if v.is_null() {
        return Ok(vec![]);
    }
    Ok(v.as_object().ok_or_else(bad)?.iter().collect())
}

fn check_env(key: &str, v: &Value) -> Result<()> {
    if !valid_key(key) {
        return Err(bad());
    }
    if v.is_null() {
        return Ok(());
    }
    let s = v.as_str().ok_or_else(bad)?;
    let valid = match key {
        "AGENT_HERDER_RESUME_AFTER_STARTUP_HOLD" => matches!(s, "enabled" | "disabled"),
        "AGENT_HERDER_UNFINISHED_JUDGE_REASONING_EFFORT" => matches!(
            s.trim().to_lowercase().as_str(),
            "" | "low" | "high" | "max"
        ),
        "AGENT_HERDER_BROWSER_WORKER_PORT" => {
            s.is_empty() || s.trim().parse::<u16>().is_ok_and(|p| p > 0)
        }
        _ => true,
    };
    if !valid || s.contains(['\r', '\n', '\0']) {
        Err(bad())
    } else {
        Ok(())
    }
}

impl Document {
    pub fn update(&mut self, body: Value) -> Result<Value> {
        let mut applied = vec![];
        let mut results = json!({});
        if body.as_object().ok_or_else(bad)?.keys().any(|k| {
            !matches!(
                k.as_str(),
                "environment"
                    | "fleetNode"
                    | "secrets"
                    | "profiles"
                    | "projects"
                    | "baseVersion"
                    | "modelAdmission"
            )
        }) {
            return Err(bad());
        }
        for (key, value) in entries(&body["environment"])? {
            if let Err(err) = check_env(key, value) {
                let private = secret(key);
                let old = self.effective(key, &self.env(), &self.vault()?);
                let state = summary(old.as_ref(), private);
                self.append_audit(&json!({"id":id()?,"actor":"owner","at":now(),"action":"refused","changed":false,
                    "key":if valid_key(key){key}else{"(invalid)"},"entity":"herder.env","kind":if private{"secret"}else{"value"},
                    "before":state,"after":state,"reason":"Недопустимое значение настройки"}));
                self.commit()?;
                return Err(err);
            }
        }
        self.adopt_legacy()?;
        for (field, entity) in [("environment", "herder.env"), ("fleetNode", "node-config")] {
            for (k, v) in entries(&body[field])? {
                applied.push(self.change(entity, k, v.clone(), None)?);
            }
        }
        for (k, op) in entries(&body["secrets"])? {
            if !secret(k) || !valid_key(k) || !op.is_object() {
                return Err(bad());
            }
            let mut meta = self.json(META, json!({}))?;
            if op["operation"] == "revoke" {
                applied.push(self.change("herder.env", k, Value::Null, None)?);
                meta.as_object_mut().ok_or_else(storage)?.remove(k);
                self.save(META, &meta);
                results[k] = json!({"revoked":true});
            } else if op.get("purpose").is_some() || op.get("expiresAt").is_some() {
                for f in ["purpose", "expiresAt"] {
                    if let Some(v) = op.get(f) {
                        if !v.is_string() {
                            return Err(bad());
                        }
                        meta[k][f] = v.clone()
                    }
                }
                meta[k]["updatedAt"] = json!(now());
                meta[k]["updatedBy"] = json!("owner");
                results[k] = meta[k].clone();
                self.save(META, &meta);
            } else {
                let v = self.effective(k, &self.env(), &self.vault()?);
                let s = summary(v.as_ref(), true);
                let present = s["configured"] == true;
                let matches = op
                    .get("fingerprint")
                    .is_none_or(|fp| fp == &s["fingerprint"]);
                let expired = meta[k]["expiresAt"]
                    .as_str()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .is_some_and(|t| {
                        t < chrono::DateTime::<chrono::Utc>::from(std::time::SystemTime::now())
                    });
                results[k] = json!({"key":k,"present":present,"matches":matches,"expired":expired,"state":if !present{"absent"}else if expired{"expired"}else if matches{"ok"}else{"changed"},"fingerprint":s["fingerprint"],"consumers":super::catalog::describe(&format!("herder.env/{k}")).map(|c|c.2).unwrap_or_default()});
            }
        }
        if !body["profiles"].is_null() {
            let mut list = self.json(PROFILES, profiles())?;
            for p in body["profiles"].as_array().ok_or_else(bad)? {
                let id = p["id"].as_str().filter(|v| !v.is_empty()).ok_or_else(bad)?;
                let mut next = json!({"id":id,"humanName":p["humanName"].as_str().unwrap_or(id),"action":p["action"].as_str().unwrap_or("Профиль ИИ."),"scope":{"kind":"mesh"},"harness":p["harness"].as_str().unwrap_or("codex")});
                for f in ["scope", "model", "fallbackModels", "allowedTools", "limits"] {
                    if let Some(v) = p.get(f) {
                        next[f] = v.clone()
                    }
                }
                upsert(&mut list, id, next)?;
            }
            self.save(PROFILES, &list);
        }
        if !body["projects"].is_null() {
            let profiles = self.json(PROFILES, profiles())?;
            for p in body["projects"].as_array().ok_or_else(bad)? {
                let mut next = json!({});
                for f in ["id", "name", "path"] {
                    next[f] = json!(
                        p[f].as_str()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .ok_or_else(bad)?
                    )
                }
                if let Some(id) = p["profileId"].as_str().filter(|s| !s.is_empty()) {
                    if !profiles
                        .as_array()
                        .ok_or_else(storage)?
                        .iter()
                        .any(|v| v["id"] == id)
                    {
                        return Err(bad());
                    }
                    next["profileId"] = json!(id);
                }
                if !p["escalation"].is_null() {
                    let e = &p["escalation"];
                    if e.as_object().is_none_or(|o| o.len() != 1)
                        || e["noticePlaceObjectId"]
                            .as_str()
                            .is_none_or(|s| s.trim().is_empty())
                    {
                        return Err(bad());
                    }
                    next["escalation"] = e.clone()
                }
                let id = next["id"].as_str().ok_or_else(bad)?.to_owned();
                applied.push(self.change("project", &id, next, None)?);
            }
        }
        if !body["modelAdmission"].is_null() {
            let value = body["modelAdmission"].clone();
            herder::application::model_admission::parse_limits(&value).map_err(|_| bad())?;
            applied.push(self.change("model-admission", "limits", value, None)?);
        }
        self.complete(applied, results)
    }
    fn complete(&mut self, applied: Vec<Value>, results: Value) -> Result<Value> {
        let mut view = self.view()?;
        view["applied"] = json!(applied);
        if results != json!({}) {
            view["results"] = results
        }
        self.commit()?;
        Ok(view)
    }
    pub fn rollback(&mut self, body: Value, tag: Option<&str>) -> Result<Value> {
        let entity = body["entity"].as_str().ok_or_else(bad)?;
        let k = body["key"].as_str().ok_or_else(bad)?;
        if !matches!(entity, "herder.env" | "node-config") {
            return Err(bad());
        }
        let view = self.view()?;
        let requested = body
            .get("historyId")
            .map(|v| v.as_str().filter(|s| !s.is_empty()).ok_or_else(bad))
            .transpose()?;
        let mut history = self.json(HISTORY, json!([]))?;
        let entries = history.as_array_mut().ok_or_else(storage)?;
        // A recorded revision identifies the original operation even after newer edits.
        let replay = tag.and_then(|t| {
            entries.iter().rposition(|e| {
                e["entity"] == entity
                    && e["key"] == k
                    && e["rollbackBaseEtag"] == t
                    && requested.is_none_or(|id| e["id"] == id || e["auditId"] == id)
            })
        });
        let stale = tag.is_some_and(|t| view["etag"] != t);
        let conflict = || {
            (
                axum::http::StatusCode::PRECONDITION_FAILED,
                axum::Json(
                    json!({"ok":false,"code":"version_conflict","error":"Версия настроек изменилась","difference":[],"current":{"etag":view["etag"],"records":view["records"]}}),
                ),
            )
        };
        if stale && replay.is_none() && requested.is_none() {
            return Err(conflict());
        }
        let index = replay
            .or_else(|| {
                entries.iter().rposition(|e| {
                    e["entity"] == entity
                        && e["key"] == k
                        && requested.is_none_or(|id| e["id"] == id || e["auditId"] == id)
                        && (requested.is_some() || tag.is_none() || e["rolledBackBy"].is_null())
                })
            })
            .ok_or_else(bad)?;
        let entry = &entries[index];
        let history_id = entry["id"].as_str().ok_or_else(storage)?;
        // TS appends the rollback audit before rewriting history. Its audit
        // receipt also resolves a crash between these writes.
        let receipt = self
            .raw(AUDIT)
            .unwrap_or("")
            .lines()
            .rev()
            .filter_map(|s| serde_json::from_str::<Value>(s).ok())
            .find(|r| {
                r["action"] == "rollback"
                    && r["entity"] == entity
                    && r["key"] == k
                    && (r["historyId"] == history_id
                        || entry["rolledBackBy"]
                            .as_str()
                            .is_some_and(|id| r["id"] == id))
            });
        if let Some(mut row) = receipt {
            super::view::redact_row(&mut row);
            if entry["rolledBackBy"].is_null() {
                entries[index]["rolledBackBy"] = row["id"].clone();
                self.save(HISTORY, &history);
                self.commit()?;
            }
            let mut answer = view;
            answer["applied"] = json!([row]);
            return Ok(answer);
        }
        if !entry["rolledBackBy"].is_null() {
            return Err(storage());
        }
        if stale {
            return Err(conflict());
        }
        self.adopt_legacy()?;
        let mut history = self.json(HISTORY, json!([]))?;
        let e = &mut history[index];
        let prev = if e["previousPresent"] != true {
            Value::Null
        } else if !e["previousSecretRef"].is_null() {
            let r = &e["previousSecretRef"];
            if r["key"] != k {
                return Err(storage());
            }
            let index = r["index"]
                .as_u64()
                .and_then(|i| usize::try_from(i).ok())
                .ok_or_else(storage)?;
            self.vault()?["previous"][k]
                .get(index)
                .filter(|v| v.is_string())
                .cloned()
                .ok_or_else(storage)?
        } else {
            e.get("previousValue").cloned().ok_or_else(storage)?
        };
        let rec = self.change(entity, k, prev, Some(e["id"].as_str().ok_or_else(storage)?))?;
        e["rollbackBaseEtag"] = view["etag"].clone();
        e["rolledBackBy"] = rec["id"].clone();
        self.save(HISTORY, &history);
        self.complete(vec![rec], json!({}))
    }
    fn change(&mut self, entity: &str, k: &str, next: Value, undo: Option<&str>) -> Result<Value> {
        let private = secret(k) && entity == "herder.env";
        let mut vault = self.vault()?;
        let old = match entity {
            "herder.env" => {
                check_env(k, &next)?;
                let old = self.effective(k, &self.env(), &vault);
                let mut lines: Vec<String> = self
                    .raw(ENV)
                    .unwrap_or("")
                    .lines()
                    .filter(|line| env_line(line).is_none_or(|(key, _)| key != k))
                    .map(str::to_owned)
                    .collect();
                if private {
                    let secrets = vault["secrets"].as_object_mut().ok_or_else(storage)?;
                    if let Some(s) = next.as_str() {
                        secrets.insert(k.into(), next.clone());
                        lines.push(format!("{k}={}", fingerprint(s)))
                    } else {
                        secrets.remove(k);
                    }
                } else if let Some(s) = next.as_str() {
                    let quoted = if s
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&b))
                    {
                        s.into()
                    } else {
                        format!(
                            "\"{}\"",
                            s.replace('\\', "\\\\")
                                .replace('"', "\\\"")
                                .replace('$', "\\$")
                        )
                    };
                    lines.push(format!("{k}={quoted}"))
                }
                self.put(ENV, format!("{}\n", lines.join("\n")));
                old
            }
            "node-config" => {
                let mut node = self.json(NODE, Value::Null)?;
                if matches!(k, "hostId" | "sourceSha")
                    || secret(k)
                    || redact(&next) != next
                    || next.to_string().len() > 65536
                {
                    return Err(bad());
                }
                let map = node.as_object_mut().ok_or_else(bad)?;
                let old = map.remove(k);
                if old.as_ref().is_some_and(|v| redact(v) != *v) {
                    return Err(bad());
                }
                if !next.is_null() {
                    map.insert(k.into(), next.clone());
                }
                self.save(NODE, &node);
                old
            }
            "project" => {
                let mut list = self.json(PROJECTS, json!([]))?;
                let old = upsert(&mut list, k, next.clone())?;
                self.save(PROJECTS, &list);
                old
            }
            "model-admission" => {
                let old = if self.raw(MODEL_ADMISSION).is_some() {
                    Some(self.json(MODEL_ADMISSION, Value::Null)?)
                } else {
                    None
                };
                herder::application::model_admission::parse_limits(&next).map_err(|_| bad())?;
                self.save(MODEL_ADMISSION, &next);
                old
            }
            _ => return Err(bad()),
        };
        let new = (!next.is_null()).then_some(&next);
        let changed = old.as_ref() != new;
        let mut row = json!({"id":id()?,"at":now(),"actor":"owner","action":if undo.is_some(){"rollback"}else if new.is_some(){"set"}else{"delete"},"entity":entity,"key":k,"kind":if private{"secret"}else{"value"},"before":summary(old.as_ref(),private),"after":summary(new,private),"changed":changed});
        if let Some(id) = undo {
            row["historyId"] = json!(id)
        } else if changed {
            let mut history = self.json(HISTORY, json!([]))?;
            let mut entry = json!({"id":id()?,"at":row["at"],"actor":"owner","entity":entity,"key":k,"kind":row["kind"],"previousPresent":old.is_some(),"auditId":row["id"]});
            if let Some(v) = old {
                if private {
                    let stack = vault["previous"]
                        .as_object_mut()
                        .ok_or_else(storage)?
                        .entry(k.to_owned())
                        .or_insert_with(|| json!([]))
                        .as_array_mut()
                        .ok_or_else(storage)?;
                    entry["previousSecretRef"] = json!({"key":k,"index":stack.len()});
                    stack.push(v);
                } else {
                    entry["previousValue"] = if entity == "project" {
                        json!(v.to_string())
                    } else {
                        v
                    }
                }
            }
            row["historyId"] = entry["id"].clone();
            history.as_array_mut().ok_or_else(storage)?.push(entry);
            self.save(HISTORY, &history);
        }
        if private {
            self.save(VAULT, &vault)
        }
        self.append_audit(&row);
        Ok(row)
    }
    fn append_audit(&mut self, row: &Value) {
        let mut log = self.raw(AUDIT).unwrap_or("").to_owned();
        if !log.is_empty() && !log.ends_with('\n') {
            log.push('\n')
        }
        log.push_str(&row.to_string());
        log.push('\n');
        self.put(AUDIT, log);
    }
}
fn upsert(list: &mut Value, id: &str, next: Value) -> Result<Option<Value>> {
    let items = list.as_array_mut().ok_or_else(storage)?;
    if let Some(item) = items.iter_mut().find(|v| v["id"] == id) {
        Ok(Some(std::mem::replace(item, next)))
    } else {
        items.push(next);
        Ok(None)
    }
}
