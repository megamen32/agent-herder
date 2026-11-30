use super::{Result, storage, store::*};
use serde_json::json;
use std::collections::BTreeMap;

impl Document {
    pub(super) fn adopt_legacy(&mut self) -> Result<()> {
        let mut vault = self.vault()?;
        let mut env = String::new();
        let mut adopted = BTreeMap::new();
        for line in self.raw(ENV).unwrap_or("").split_inclusive('\n') {
            if let Some((key, value)) = env_line(line)
                && secret(key)
                && !is_marker(&value)
            {
                let raw = json!(value);
                if vault["secrets"].get(key).is_some_and(|v| v != &raw)
                    || adopted
                        .insert(key.to_owned(), raw.clone())
                        .is_some_and(|v| v != raw)
                {
                    return Err(storage());
                }
                env.push_str(&format!("{key}={}", fingerprint(&value)));
                if line.ends_with('\n') {
                    env.push('\n')
                }
            } else {
                env.push_str(line)
            }
        }
        let mut changed = !adopted.is_empty();
        if changed {
            vault["secrets"]
                .as_object_mut()
                .ok_or_else(storage)?
                .extend(adopted);
            self.put(ENV, env);
        }
        let mut history = self.json(HISTORY, json!([]))?;
        let mut migrated = false;
        for e in history.as_array_mut().ok_or_else(storage)? {
            if e["entity"] != "herder.env" || e["kind"] != "secret" {
                continue;
            }
            let Some(v) = e.get("previousValue").cloned() else {
                continue;
            };
            let key = e["key"]
                .as_str()
                .filter(|k| secret(k))
                .ok_or_else(storage)?;
            if !v.is_string() || e["previousPresent"] != true {
                return Err(storage());
            }
            let stack = vault["previous"]
                .as_object_mut()
                .ok_or_else(storage)?
                .entry(key.to_owned())
                .or_insert_with(|| json!([]))
                .as_array_mut()
                .ok_or_else(storage)?;
            if let Some(r) = e.get("previousSecretRef") {
                if r["key"] != key
                    || r["index"]
                        .as_u64()
                        .and_then(|i| usize::try_from(i).ok())
                        .and_then(|i| stack.get(i))
                        != Some(&v)
                {
                    return Err(storage());
                }
            } else {
                let index = stack.iter().position(|item| item == &v).unwrap_or_else(|| {
                    stack.push(v);
                    stack.len() - 1
                });
                e["previousSecretRef"] = json!({"key":key,"index":index});
            }
            e.as_object_mut()
                .ok_or_else(storage)?
                .remove("previousValue");
            migrated = true;
        }
        if migrated {
            self.save(HISTORY, &history);
            changed = true
        }
        if changed {
            self.save(VAULT, &vault);
        }
        Ok(())
    }
}
