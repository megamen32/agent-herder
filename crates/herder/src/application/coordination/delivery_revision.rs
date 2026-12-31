use std::{collections::BTreeMap, process::Stdio, time::Duration};

pub(super) fn sha(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(super) fn repo(url: &str) -> Option<&str> {
    let (repo, _) = url
        .strip_prefix("https://github.com/")?
        .split_once("/pull/")?;
    Some(repo)
}

pub(super) fn compare_path(repo: &str, live: &str, merged: &str) -> Option<String> {
    let revision = live.strip_prefix("dev-").unwrap_or(live);
    let release_tag = revision.strip_prefix('v').is_some_and(|tag| {
        let mut parts = tag.split('.');
        parts.clone().count() == 3
            && parts.all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
    });
    (sha(merged) && (sha(revision) || release_tag))
        .then(|| format!("repos/{repo}/compare/{merged}...{revision}"))
}

pub(super) async fn installed(repo: &str, merged: &str, live: &str) -> bool {
    let Some(path) = compare_path(repo, live, merged) else {
        return false;
    };
    let output = tokio::process::Command::new("gh")
        .args(["api", "--hostname", "github.com", &path, "--jq", ".status"])
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(Duration::from_secs(10), output).await {
        Ok(Ok(reply)) if reply.status.success() => matches!(
            String::from_utf8_lossy(&reply.stdout).trim(),
            "ahead" | "identical"
        ),
        _ => false,
    }
}

fn running_label(output: &str) -> Option<String> {
    let value = output.trim().strip_prefix("true ")?;
    sha(value).then(|| value.to_owned())
}

pub(super) async fn revision(
    repo: &str,
    containers: &BTreeMap<String, String>,
    version: &str,
) -> Option<String> {
    if repo == "megamen32/agent-herder" {
        // Use the manifest next to the executable of this process, not the
        // mutable install selector or the last deployed receipt.
        let executable = std::env::current_exe().ok();
        let manifest = executable
            .as_deref()
            .and_then(|path| path.parent())
            .map(|dir| dir.join("rust-runtime.json"));
        if let Some(manifest) = manifest
            && let Ok(bytes) = tokio::fs::read(manifest).await
            && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
            && let Some(source) = value["source_sha"].as_str().filter(|value| sha(value))
        {
            return Some(source.into());
        }
        return Some(version.into());
    }
    let name = containers.get(repo).map(String::as_str).or_else(|| {
        (repo == "megamen32/universal-userio").then_some("userio-airlock-standalone-move-userio-1")
    })?;
    let output = tokio::process::Command::new("docker")
        .args([
            "inspect",
            "--type",
            "container",
            "--format",
            r#"{{.State.Running}} {{index .Config.Labels "org.opencontainers.image.revision"}}"#,
            "--",
            name,
        ])
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    let reply = tokio::time::timeout(Duration::from_secs(5), output)
        .await
        .ok()?
        .ok()?;
    reply
        .status
        .success()
        .then(|| running_label(&String::from_utf8_lossy(&reply.stdout)))
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_running_image_counts_and_comparison_is_in_the_same_repo() {
        let live = "a".repeat(40);
        let merged = "b".repeat(40);
        assert!(running_label(&format!("false {live}")).is_none());
        assert!(running_label("true latest").is_none());
        assert_eq!(
            running_label(&format!("true {live}\n")).as_deref(),
            Some(live.as_str())
        );
        let repo = repo("https://github.com/megamen32/universal-userio/pull/18").unwrap();
        assert_eq!(
            compare_path(repo, &format!("dev-{live}"), &merged).unwrap(),
            format!("repos/megamen32/universal-userio/compare/{merged}...{live}")
        );
        assert!(compare_path(repo, "latest", &merged).is_none());
    }
}
