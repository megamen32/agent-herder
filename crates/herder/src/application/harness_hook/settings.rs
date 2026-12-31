use super::plan::{EVENTS, Part, builtins};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct Settings {
    pub external: Vec<Part>,
    /// Local profile identifiers mapped to a worker-models account place.
    pub account_places: BTreeMap<String, String>,
}

pub fn directory(home: &Path) -> PathBuf {
    home.join(".local/state/agent-herder/plugin-hooks")
}

fn verify(part: &Part) -> bool {
    !part.id.is_empty()
        && part.id.len() <= 64
        && part
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && !part.title.trim().is_empty()
        && !part.description.trim().is_empty()
        && !part.events.is_empty()
        && part.events.iter().all(|e| EVENTS.contains(&e.as_str()))
        && (1..=3000).contains(&part.timeout_ms)
        && part
            .matcher
            .as_ref()
            .is_none_or(|m| m == "*" || regex::Regex::new(m).is_ok())
        && part
            .command
            .first()
            .is_some_and(|exe| Path::new(exe).is_absolute())
}

pub fn settings(dir: &Path) -> io::Result<Settings> {
    let bytes = match fs::read(dir.join("settings.json")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Settings::default()),
        Err(e) => return Err(e),
    };
    Ok(serde_json::from_slice(&bytes)?)
}

pub fn catalogue(external: Vec<Part>) -> (Vec<Part>, Vec<String>) {
    let mut parts = builtins();
    let mut warnings = Vec::new();
    for part in external {
        if !verify(&part) || parts.iter().any(|p| p.id == part.id) {
            warnings.push(format!("Некорректная или повторная часть: {}", part.id));
        } else {
            parts.push(part);
        }
    }
    (parts, warnings)
}

pub fn configured(dir: &Path, parts: &mut [Part]) {
    for part in parts {
        if let Ok(enabled) = fs::read(dir.join("enabled").join(&part.id))
            .and_then(|v| serde_json::from_slice::<bool>(&v).map_err(io::Error::other))
        {
            part.enabled = enabled;
        }
    }
}

pub fn set(dir: &Path, id: &str, enabled: bool) -> io::Result<bool> {
    if !catalogue(settings(dir)?.external)
        .0
        .iter()
        .any(|part| part.id == id)
    {
        return Ok(false);
    }
    atomic(
        &dir.join("enabled").join(id),
        &serde_json::to_vec(&enabled)?,
    )?;
    Ok(true)
}

pub fn panel(dir: &Path) -> Value {
    let (mut parts, mut warnings) = match settings(dir) {
        Ok(s) => catalogue(s.external),
        Err(_) => (
            builtins(),
            vec!["Не удалось прочитать настройки частей хуков.".into()],
        ),
    };
    configured(dir, &mut parts);
    let parts: Vec<_> = parts
        .into_iter()
        .map(|part| {
            let last = fs::read(dir.join("last").join(&part.id))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
            let mut view = json!(part);
            view.as_object_mut().expect("part object").remove("command");
            view["lastRun"] = json!(last);
            view
        })
        .collect();
    json!({"parts":parts,"warnings":warnings})
}

/// Writes on the same filesystem with private permissions and atomic replacement.
pub fn atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::{io::Write, os::unix::fs::DirBuilderExt};
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)?;
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_parts_have_safe_unique_ids_and_bounded_timeouts() {
        let mut part = builtins().remove(0);
        assert!(!verify(&part));
        part.id = "memory-brief".into();
        part.command = vec!["/usr/bin/true".into()];
        assert!(verify(&part));
        let (parts, warnings) = catalogue(vec![part.clone(), part]);
        assert_eq!(parts.last().unwrap().id, "memory-brief");
        assert_eq!(warnings.len(), 1);
        assert_eq!(
            directory(Path::new("/home/test")),
            Path::new("/home/test/.local/state/agent-herder/plugin-hooks")
        );
    }
}
