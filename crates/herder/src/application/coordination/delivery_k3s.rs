//! Read-only revision evidence from an explicitly designated Kubernetes
//! workload. Desired state and deployment revision numbers are not evidence.
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeSet, path::PathBuf, process::Stdio, time::Duration};
use tokio::io::AsyncReadExt;

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    K3s,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Target {
    #[serde(rename = "kind")]
    _kind: Kind,
    namespace: String,
    deployment: String,
    container: String,
    receipt: PathBuf,
}

fn name(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 63
        && bytes[0].is_ascii_alphanumeric()
        && bytes[bytes.len() - 1].is_ascii_alphanumeric()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

impl Target {
    fn valid(&self) -> bool {
        name(&self.namespace)
            && name(&self.deployment)
            && name(&self.container)
            && self.receipt.is_absolute()
    }
}

fn matching(target: &Target, deployment: &Value) -> bool {
    target.valid()
        && deployment["metadata"]["name"] == target.deployment
        && deployment["metadata"]["namespace"] == target.namespace
        && deployment["metadata"]["deletionTimestamp"].is_null()
}

fn label(value: &str, key: bool) -> bool {
    !value.is_empty()
        && value.len() <= 253
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-') || (key && b == b'/')
        })
}

fn selector(target: &Target, deployment: &Value) -> Option<String> {
    if !matching(target, deployment) {
        return None;
    }
    let select = &deployment["spec"]["selector"];
    if !select["matchExpressions"].is_null()
        && !select["matchExpressions"]
            .as_array()
            .is_some_and(Vec::is_empty)
    {
        return None;
    }
    let labels = select["matchLabels"].as_object()?;
    if labels.is_empty() {
        return None;
    }
    labels
        .iter()
        .map(|(key, value)| {
            let value = value.as_str()?;
            (label(key, true) && label(value, false)).then(|| format!("{key}={value}"))
        })
        .collect::<Option<Vec<_>>>()
        .map(|parts| parts.join(","))
}

fn ready_count(target: &Target, deployment: &Value) -> Option<usize> {
    selector(target, deployment)?;
    let desired = deployment["spec"]["replicas"].as_u64()?;
    let generation = deployment["metadata"]["generation"].as_u64()?;
    if desired == 0
        || desired > 100
        || generation == 0
        || deployment["status"]["observedGeneration"].as_u64() != Some(generation)
        || [
            "replicas",
            "updatedReplicas",
            "readyReplicas",
            "availableReplicas",
        ]
        .iter()
        .any(|key| deployment["status"][*key].as_u64() != Some(desired))
        || (!deployment["status"]["unavailableReplicas"].is_null()
            && deployment["status"]["unavailableReplicas"].as_u64() != Some(0))
    {
        return None;
    }
    Some(desired as usize)
}

fn identity(value: &str) -> Option<String> {
    let raw = value
        .strip_prefix("docker-pullable://")
        .or_else(|| value.strip_prefix("containerd://"))
        .or_else(|| value.strip_prefix("docker://"))
        .unwrap_or(value);
    let digest = if let Some((image, digest)) = raw.split_once('@') {
        if image.is_empty() {
            return None;
        }
        digest
    } else {
        raw
    };
    let hash = digest.strip_prefix("sha256:")?;
    (hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| hash.to_ascii_lowercase())
}

fn controller(value: &Value, kind: &str) -> Option<(String, String)> {
    let mut owners = value["metadata"]["ownerReferences"]
        .as_array()?
        .iter()
        .filter(|owner| owner["controller"] == true);
    let owner = owners.next()?;
    if owners.next().is_some() || owner["kind"] != kind {
        return None;
    }
    let name = owner["name"].as_str()?;
    let uid = owner["uid"].as_str()?;
    (self::name(name) && !uid.is_empty()).then(|| (name.to_owned(), uid.to_owned()))
}

struct Running {
    replica_set: (String, String),
    digest: String,
}

fn running(target: &Target, deployment: &Value, pods: &Value) -> Option<Running> {
    let desired = ready_count(target, deployment)?;
    let labels = deployment["spec"]["selector"]["matchLabels"].as_object()?;
    let pods = pods["items"].as_array()?;
    if pods.len() != desired {
        return None;
    }
    let mut names = BTreeSet::new();
    let mut observed: Option<Running> = None;
    for pod in pods {
        let pod_name = pod["metadata"]["name"].as_str()?;
        if !name(pod_name)
            || !names.insert(pod_name)
            || pod["metadata"]["namespace"] != target.namespace
            || !pod["metadata"]["deletionTimestamp"].is_null()
            || labels
                .iter()
                .any(|(key, value)| &pod["metadata"]["labels"][key.as_str()] != value)
            || pod["status"]["phase"] != "Running"
            || !pod["status"]["conditions"]
                .as_array()?
                .iter()
                .any(|c| c["type"] == "Ready" && c["status"] == "True")
        {
            return None;
        }
        let replica_set = controller(pod, "ReplicaSet")?;
        let mut containers = pod["status"]["containerStatuses"]
            .as_array()?
            .iter()
            .filter(|c| c["name"] == target.container);
        let container = containers.next()?;
        if containers.next().is_some()
            || container["ready"] != true
            || !container["state"]["running"].is_object()
        {
            return None;
        }
        let digest = identity(container["imageID"].as_str()?)?;
        match &observed {
            None => {
                observed = Some(Running {
                    replica_set,
                    digest,
                })
            }
            Some(old) if old.replica_set == replica_set && old.digest == digest => {}
            Some(_) => return None,
        }
    }
    observed
}

fn source(
    target: &Target,
    deployment: &Value,
    running: &Running,
    replica_set: &Value,
    receipt: &Value,
) -> Option<String> {
    let deployment_uid = deployment["metadata"]["uid"].as_str()?;
    if deployment_uid.is_empty()
        || replica_set["metadata"]["namespace"] != target.namespace
        || replica_set["metadata"]["name"] != running.replica_set.0
        || replica_set["metadata"]["uid"] != running.replica_set.1
        || !replica_set["metadata"]["deletionTimestamp"].is_null()
        || controller(replica_set, "Deployment")?
            != (target.deployment.clone(), deployment_uid.to_owned())
        || identity(receipt["image_id"].as_str()?)? != running.digest
    {
        return None;
    }
    let sha = receipt["source_sha"].as_str()?;
    super::sha(sha).then(|| sha.to_owned())
}

#[cfg(test)]
fn running_revision(
    target: &Target,
    deployment: &Value,
    pods: &Value,
    replica_set: &Value,
    receipt: &Value,
) -> Option<String> {
    source(
        target,
        deployment,
        &running(target, deployment, pods)?,
        replica_set,
        receipt,
    )
}

async fn read(target: &Target, args: &[&str]) -> Option<Value> {
    let reply = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::process::Command::new("kubectl")
            .args([
                "--request-timeout=4s",
                "--namespace",
                &target.namespace,
                "get",
            ])
            .args(args)
            .args(["-o", "json"])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !reply.status.success() || reply.stdout.len() > 4 * 1024 * 1024 {
        return None;
    }
    serde_json::from_slice(&reply.stdout).ok()
}

pub(super) async fn revision(target: &Target, repo: &str) -> Option<String> {
    if !target.valid() {
        return None;
    }
    // Exactly one configured Deployment, its explicit selector, and its one
    // serving ReplicaSet; no namespace discovery or fallback.
    let deployment = read(target, &["deployment", &target.deployment]).await?;
    let selector = selector(target, &deployment)?;
    let pods = read(target, &["pods", "--selector", &selector]).await?;
    let running = running(target, &deployment, &pods)?;
    let replica_set = read(target, &["replicaset", &running.replica_set.0]).await?;
    // Do not combine an old Deployment snapshot with pods from a changed
    // rollout. A changed revision of the API object means unknown this round.
    let final_deployment = read(target, &["deployment", &target.deployment]).await?;
    let version = deployment["metadata"]["resourceVersion"].as_str()?;
    if version.is_empty() || final_deployment != deployment {
        return None;
    }
    // This is a build receipt for the immutable image, not the desired
    // deployment. A stale receipt for another digest cannot prove this pod.
    let file = tokio::fs::File::open(&target.receipt).await.ok()?;
    let mut bytes = Vec::new();
    file.take(16 * 1024 + 1)
        .read_to_end(&mut bytes)
        .await
        .ok()?;
    if bytes.len() > 16 * 1024 {
        return None;
    }
    let receipt: Value = serde_json::from_slice(&bytes).ok()?;
    if !receipt["repository"].is_null() && receipt["repository"] != repo {
        return None;
    }
    source(target, &deployment, &running, &replica_set, &receipt)
}

#[cfg(test)]
#[path = "delivery_k3s_tests.rs"]
mod tests;
