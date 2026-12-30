//! OpenCode JSONC configuration and project-local pin management.
use super::*;

pub(super) const LOCAL: &str = ".opencode/opencode.jsonc";
pub(super) fn invalid() -> io::Error {
    io::Error::other("неверный аккаунт или формат настроек OpenCode")
}
pub(super) fn parse(text: &str) -> io::Result<CstRootNode> {
    CstRootNode::parse(text, &Default::default()).map_err(|_| invalid())
}
pub(super) fn input(value: &Value) -> Input {
    match value {
        Value::Null => Input::Null,
        Value::Bool(b) => Input::Bool(*b),
        Value::Number(n) => Input::Number(n.to_string()),
        Value::String(s) => Input::String(s.clone()),
        Value::Array(a) => Input::Array(a.iter().map(input).collect()),
        Value::Object(o) => Input::Object(o.iter().map(|(k, v)| (k.clone(), input(v))).collect()),
    }
}
pub(super) fn put(object: &CstObject, key: &str, value: &Value) {
    if let Some(prop) = object.get(key) {
        if prop.value().and_then(|v| v.to_serde_value()).as_ref() != Some(value) {
            prop.set_value(input(value));
        }
    } else {
        object.append(key, input(value));
    }
}
pub(super) fn pinned(base: &Value, alias: &str, prefix: &str, known: &[&str]) -> io::Result<Value> {
    let mut result = base.clone();
    let models = result
        .get_mut("models")
        .and_then(Value::as_object_mut)
        .ok_or_else(invalid)?;
    if models.values().any(|model| !model.is_object()) {
        return Err(invalid());
    }
    models.retain(|name, model| {
        let id = model["modelID"].as_str().unwrap_or(name);
        let suffix = match id.split_once('/') {
            None => id,
            Some((owner, suffix)) if known.contains(&owner) => suffix,
            Some(_) => return false,
        };
        model["modelID"] = json!(format!("{prefix}/{suffix}"));
        true
    });
    let name = base["name"].as_str().unwrap_or("GPT");
    let name = name
        .strip_suffix(')')
        .and_then(|trimmed| trimmed.rsplit_once(" (").map(|(base, _)| base))
        .unwrap_or(name);
    result["name"] = json!(format!("{name} · {alias}"));
    Ok(result)
}
pub(super) fn override_text(text: &str, provider: &str, pin: &Value) -> io::Result<String> {
    let root = parse(text)?;
    let target = root
        .object_value()
        .and_then(|o| o.object_value_or_create("providers"))
        .and_then(|o| o.object_value_or_create(provider))
        .ok_or_else(invalid)?;
    put(&target, "name", &pin["name"]);
    let models = target
        .object_value_or_create("models")
        .ok_or_else(invalid)?;
    for (name, row) in pin["models"].as_object().ok_or_else(invalid)? {
        put(
            &models.object_value_or_create(name).ok_or_else(invalid)?,
            "modelID",
            &row["modelID"],
        );
    }
    Ok(root.to_string())
}
pub(super) fn replace(file: &Path, old: Option<&str>, new: &str) -> io::Result<()> {
    use std::io::Write;
    if old == Some(new) {
        return Ok(());
    }
    let dir = file.parent().ok_or_else(invalid)?;
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(new.as_bytes())?;
    if let Some(old) = old {
        if fs::read_to_string(file)? != old || file.is_symlink() {
            return Err(invalid());
        }
        let backup = file.with_extension("jsonc.herder.bak");
        if !backup.try_exists()? {
            let mut copy = tempfile::NamedTempFile::new_in(dir)?;
            copy.write_all(old.as_bytes())?;
            copy.persist_noclobber(backup).map_err(|e| e.error)?;
        }
        temp.persist(file).map_err(|e| e.error)?;
    } else {
        temp.persist_noclobber(file).map_err(|e| e.error)?;
    }
    Ok(())
}

pub(super) fn clear(text: &str, pins: &Value) -> io::Result<String> {
    let root = parse(text)?;
    let Some(providers) = root
        .object_value()
        .and_then(|o| o.object_value("providers"))
    else {
        return Ok(text.into());
    };
    let remove = |obj: &CstObject, key: &str, expected: &Value| {
        if let Some(prop) = obj.get(key)
            && prop.value().and_then(|v| v.to_serde_value()).as_ref() == Some(expected)
        {
            prop.remove();
        }
    };
    for (id, pin) in pins.as_object().ok_or_else(invalid)? {
        let Some(target) = providers.object_value(id) else {
            continue;
        };
        remove(&target, "name", &pin["name"]);
        if let Some(models) = target.object_value("models") {
            for (name, row) in pin["models"].as_object().ok_or_else(invalid)? {
                if let Some(model) = models.object_value(name) {
                    remove(&model, "modelID", &row["modelID"]);
                }
            }
        }
    }
    Ok(root.to_string())
}
pub(super) fn apply(mut text: String, pins: &Value) -> io::Result<String> {
    for (provider, pin) in pins.as_object().ok_or_else(invalid)? {
        text = override_text(&text, provider, pin)?;
    }
    Ok(text)
}
// Keep only the public fields written here, never provider credentials.
pub(super) fn local(file: &Path, pins: Option<&Value>) -> io::Result<Vec<&'static str>> {
    let marker = file.with_extension("jsonc.herder-pins");
    let previous = if marker.try_exists()? {
        Some(fs::read_to_string(&marker)?)
    } else {
        None
    };
    if previous.is_none() && pins.is_none() {
        return Ok(Vec::new());
    }
    let state: Value = match previous.as_deref() {
        Some(raw) => serde_json::from_str(raw).map_err(|_| invalid())?,
        None => Value::Null,
    };
    let old = if file.try_exists()? {
        Some(fs::read_to_string(file)?)
    } else {
        None
    };
    let backup_exists = file.with_extension("jsonc.herder.bak").try_exists()?;
    let created = old.is_none() || state["created"] == true;
    let mut written = Vec::new();
    if let Some(pins) = pins {
        let before = old.as_deref().unwrap_or("{}");
        let new = apply(before.to_owned(), pins)?;
        if old.is_none() {
            written.push(LOCAL);
        }
        replace(file, old.as_deref(), &new)?;
        if old.is_some() && !backup_exists {
            written.push(".opencode/opencode.jsonc.herder.bak");
        } else if old.is_some() && previous.is_some() && backup_exists {
            written.push(".opencode/opencode.jsonc.herder.bak");
        }
        written.push(".opencode/opencode.jsonc.herder-pins");
        replace(
            &marker,
            previous.as_deref(),
            &json!({"created":created,"pins":pins}).to_string(),
        )?;
    } else {
        if let Some(text) = old.as_deref() {
            if created && !file.is_symlink() && text == apply("{}".into(), &state["pins"])? {
                fs::remove_file(file)?;
            } else {
                replace(file, Some(text), &clear(text, &state["pins"])?)?;
            }
        }
        fs::remove_file(marker)?;
    }
    Ok(written)
}
