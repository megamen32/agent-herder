//! OpenCode JSONC configuration editing and project-local overlays.
use super::*;

const LOCAL: &str = ".opencode/opencode.jsonc";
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
/// How herder calls a model of an account, without the names of other accounts.

pub(super) fn overlay(object: &CstObject, tree: &Value) -> io::Result<()> {
    for (key, value) in tree.as_object().ok_or_else(invalid)? {
        match value {
            Value::Object(_) => overlay(
                &object.object_value_or_create(key).ok_or_else(invalid)?,
                value,
            )?,
            _ => put(object, key, value),
        }
    }
    Ok(())
}
/// Takes back what `overlay` wrote, unless somebody changed it since.
pub(super) fn withdraw(object: &CstObject, tree: &Value) {
    for (key, expected) in tree.as_object().into_iter().flatten() {
        let Some(prop) = object.get(key) else {
            continue;
        };
        if expected.is_object() {
            let Some(inner) = object.object_value(key) else {
                continue;
            };
            withdraw(&inner, expected);
            if inner.properties().is_empty() {
                prop.remove();
            }
        } else if prop.value().and_then(|v| v.to_serde_value()).as_ref() == Some(expected) {
            prop.remove();
        }
    }
}
pub(super) fn edited(
    text: &str,
    edit: impl FnOnce(&CstObject) -> io::Result<()>,
) -> io::Result<String> {
    let root = parse(text)?;
    edit(&root.object_value().ok_or_else(invalid)?)?;
    Ok(root.to_string())
}
/// The tree a marker file remembers. Up to 29.12.2026 it held only providers.
pub(super) fn remembered(state: &Value) -> Value {
    if state["pins"].is_object() {
        json!({"providers": state["pins"]})
    } else {
        state["tree"].clone()
    }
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
// Keep only the public fields written here, never provider credentials.
pub(super) fn local(file: &Path, tree: Option<&Value>) -> io::Result<Vec<&'static str>> {
    let marker = file.with_extension("jsonc.herder-pins");
    let read = |file: &Path| {
        file.try_exists()?
            .then(|| fs::read_to_string(file))
            .transpose()
    };
    let previous = read(&marker)?;
    if previous.is_none() && tree.is_none() {
        return Ok(Vec::new());
    }
    let state: Value = match previous.as_deref() {
        Some(raw) => serde_json::from_str(raw).map_err(|_| invalid())?,
        None => Value::Null,
    };
    let old = read(file)?;
    let had_backup = file.with_extension("jsonc.herder.bak").try_exists()?;
    let created = old.is_none() || state["created"] == true;
    let own = edited(old.as_deref().unwrap_or("{}"), |root| {
        withdraw(root, &remembered(&state));
        Ok(())
    })?;
    // Nothing of anybody else is left in the file herder made.
    let empty = created && own.split_whitespace().collect::<String>() == "{}";
    let Some(tree) = tree else {
        if empty && !file.is_symlink() {
            if old.is_some() {
                fs::remove_file(file)?;
            }
        } else if let Some(text) = old.as_deref() {
            replace(file, Some(text), &own)?;
        }
        fs::remove_file(marker)?;
        return Ok(Vec::new());
    };
    let new = edited(if empty { "{}" } else { &own }, |root| overlay(root, tree))?;
    let same = |text: &str| parse(text).ok().and_then(|root| root.to_serde_value());
    if old.as_deref().and_then(same) != same(&new) {
        replace(file, old.as_deref(), &new)?;
    }
    let mut written = vec![".opencode/opencode.jsonc.herder-pins"];
    if old.is_none() {
        written.push(LOCAL);
    } else if !had_backup || previous.is_some() {
        written.push(".opencode/opencode.jsonc.herder.bak");
    }
    replace(
        &marker,
        previous.as_deref(),
        &json!({"created":created,"tree":tree}).to_string(),
    )?;
    Ok(written)
}
