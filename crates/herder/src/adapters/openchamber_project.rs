//! OpenChamber 2.12 project membership for local worker routes.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

pub fn local(endpoint: Option<&str>) -> bool {
    endpoint
        .and_then(|s| reqwest::Url::parse(s).ok())
        .is_some_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && (url.host_str() == Some("localhost")
                    || url.host_str() == Some("[::1]")
                    || url.host_str().is_some_and(|s| {
                        s.parse::<std::net::IpAddr>()
                            .is_ok_and(|ip| ip.is_loopback())
                    }))
        })
}

fn entry(settings: &Value, path: &str, topic: &str, now: i64) -> Option<Value> {
    let id = format!("path_{}", URL_SAFE_NO_PAD.encode(path));
    if !settings.is_object()
        || Path::new(path).starts_with("/tmp")
        || settings.get("projects").is_some_and(|p| !p.is_array())
        || settings["projects"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|p| {
                p["id"] == id
                    || p["path"]
                        .as_str()
                        .is_some_and(|s| Path::new(s) == Path::new(path))
            })
        || settings["removedProjectIds"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|v| v.as_str().is_some_and(|s| s.trim() == id))
        || ["projectRemovals", "projectRemovalVersions"]
            .iter()
            .any(|key| settings[*key].get(&id).is_some())
    {
        return None;
    }
    Some(
        json!({"id":id,"path":path,"label":topic,"labelSource":"auto",
        "addedAt":now,"lastOpenedAt":now,"sidebarCollapsed":false}),
    )
}

pub fn ensure(folder: &str, topic: &str, now: i64) -> io::Result<()> {
    let Some(home) = std::env::home_dir() else {
        return Ok(());
    };
    let dir = home.join(".config/openchamber");
    let file = dir.join("settings.json");
    if !file.try_exists()? || Path::new(folder).starts_with("/tmp") {
        return Ok(());
    }
    let folder = fs::canonicalize(folder)?;
    if folder.starts_with("/tmp") {
        return Ok(());
    }
    let folder = folder.to_str().ok_or(io::ErrorKind::InvalidData)?;
    let root = super::unfinished::root::of(folder);
    let path = root.as_deref().unwrap_or(folder);

    // Publish a complete owner record exclusively. A busy lock skips this hand-out.
    let lock = dir.join("settings.json.lock");
    let mut owner = tempfile::NamedTempFile::new_in(&dir)?;
    let host = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
    let nonce = owner
        .path()
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_owned);
    writeln!(
        owner,
        "{}",
        json!({"pid":std::process::id(),"host":host.trim(),"at":now,"nonce":nonce})
    )?;
    fs::hard_link(owner.path(), &lock)?;
    let result = (|| -> io::Result<()> {
        let mut settings: Value = serde_json::from_slice(&fs::read(&file)?)?;
        let Some(project) = entry(&settings, path, topic, now) else {
            return Ok(());
        };
        if let Some(projects) = settings["projects"].as_array_mut() {
            projects.push(project);
        } else {
            settings["projects"] = json!([project]);
        }
        let mut replacement = tempfile::NamedTempFile::new_in(&dir)?;
        serde_json::to_writer(&mut replacement, &settings)?;
        replacement.persist(&file).map_err(|e| e.error)?;
        Ok(())
    })();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let held = owner.as_file().metadata()?;
        let current = lock.symlink_metadata()?;
        if (held.dev(), held.ino()) != (current.dev(), current.ino()) {
            return Err(io::Error::other("settings lock replaced"));
        }
    }
    let released = fs::remove_file(lock);
    result.and(released)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_http_servers_list_projects() {
        for (endpoint, expected) in [
            ("http://127.0.0.1:4000", true),
            ("http://[::1]", true),
            ("https://localhost", true),
            ("https://remote.example", false),
            ("", false),
        ] {
            assert_eq!(local(Some(endpoint)), expected);
        }
    }

    #[test]
    fn membership_table() {
        for (settings, path, add) in [
            (json!({}), "/a", true),
            (json!({"projects":[{"path":"/a/"}]}), "/a", false),
            (json!({"projects":[{"id":"path_L2E"}]}), "/a", false),
            (json!({"removedProjectIds":["path_L2E"]}), "/a", false),
            (json!({"projectRemovals":{"path_L2E":1}}), "/a", false),
            (
                json!({"projectRemovalVersions":{"path_L2E":2}}),
                "/a",
                false,
            ),
            (json!({}), "/tmp/a", false),
        ] {
            assert_eq!(
                entry(&settings, path, "plan", 42),
                add.then(|| json!({
                    "id":"path_L2E","path":"/a","label":"plan","labelSource":"auto",
                    "addedAt":42,"lastOpenedAt":42,"sidebarCollapsed":false
                })),
                "{settings}"
            );
        }
    }
}
