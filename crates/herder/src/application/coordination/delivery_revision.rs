use std::{collections::BTreeMap, process::Stdio, time::Duration};

#[path = "delivery_k3s.rs"]
mod k3s;

#[derive(serde::Deserialize)]
#[serde(untagged)]
pub(super) enum Target {
    Docker(String),
    K3s(k3s::Target),
}

pub(super) type Targets = BTreeMap<String, Target>;

pub(super) fn parse_targets(raw: &str) -> Targets {
    serde_json::from_str::<BTreeMap<String, serde_json::Value>>(raw)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(repo, value)| serde_json::from_value(value).ok().map(|target| (repo, target)))
        .collect()
}

fn target<'a>(repo: &str, targets: &'a Targets) -> Option<&'a Target> {
    let target = targets.get(repo)?;
    // A legacy Docker instance is not the designated UserIO production role.
    if repo == "megamen32/universal-userio" && !matches!(target, Target::K3s(_)) {
        return None;
    }
    Some(target)
}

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
    containers: &Targets,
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
    let name = match target(repo, containers)? {
        Target::K3s(target) => return k3s::revision(target, repo).await,
        Target::Docker(name) => name,
    };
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
    fn userio_never_uses_a_matching_legacy_docker_replica_as_its_live_role() {
        let userio = "megamen32/universal-userio";
        let targets: Targets = serde_json::from_value(serde_json::json!({
            (userio): "legacy-userio",
            "o/r": "ordinary-docker"
        })).unwrap();
        assert!(target(userio, &targets).is_none());
        assert!(target(userio, &Targets::new()).is_none());
        assert!(matches!(target("o/r", &targets), Some(Target::Docker(_))));
        let malformed = parse_targets(r#"{"megamen32/universal-userio":{"kind":"k3s"},"o/r":"ordinary-docker"}"#);
        assert!(target(userio, &malformed).is_none());
        assert!(matches!(target("o/r", &malformed), Some(Target::Docker(_))));
        let explicit = parse_targets(r#"{"megamen32/universal-userio":{"kind":"k3s","namespace":"synthetic","deployment":"worker","container":"app","receipt":"/synthetic/receipt.json"}}"#);
        assert!(matches!(target(userio, &explicit), Some(Target::K3s(_))));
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
