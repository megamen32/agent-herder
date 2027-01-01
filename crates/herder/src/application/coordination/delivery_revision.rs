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

fn runtime_revision(manifest: &[u8]) -> Option<String> {
    let manifest: serde_json::Value = serde_json::from_slice(manifest).ok()?;
    manifest["source_sha"].as_str().filter(|value| sha(value)).map(str::to_owned)
}

pub(super) async fn revision(
    repo: &str,
    containers: &BTreeMap<String, String>,
) -> Option<String> {
    if repo == "megamen32/agent-herder" {
        // Use the manifest next to the executable of this process, not the
        // mutable install selector or the last deployed receipt.
        let executable = std::env::current_exe().ok()?;
        let manifest = executable.parent()?.join("rust-runtime.json");
        // Without the manifest this installation has no observed revision.
        // The package version is not evidence of what source is running.
        return runtime_revision(&tokio::fs::read(manifest).await.ok()?);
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
    fn a_package_version_does_not_identify_running_source() {
        let live = "a".repeat(40);
        assert_eq!(
            runtime_revision(format!(r#"{{"source_sha":"{live}","version":1}}"#).as_bytes()),
            Some(live)
        );
        for missing in [b"{}".as_slice(), br#"{"version":"0.1.0"}"#, br#"{"source_sha":"0.1.0"}"#, b""] {
            assert_eq!(runtime_revision(missing), None);
        }
    }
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
