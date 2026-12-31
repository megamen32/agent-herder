use crate::{
    compose,
    io::{self, Result},
    model::{self, Carrier, Snapshot},
};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

const READ: Duration = Duration::from_secs(5);
const SWITCH: Duration = Duration::from_secs(90);

pub struct Target<'a> {
    pub carrier: &'a Carrier,
    pub run: &'a Path,
    pub id: &'a str,
}

impl Target<'_> {
    pub fn snapshot(&self) -> Result<Snapshot> {
        match self.carrier {
            Carrier::Compose {
                file,
                service,
                image,
            } => compose::snapshot(self.run, file, service, image, self.id),
            Carrier::K3s {
                deployment,
                container,
                image,
                ..
            } => {
                let observed = self.kube_image(deployment, container, READ)?;
                Ok(Snapshot {
                    previous: observed.image,
                    candidate: image.clone(),
                    scope: observed.uid,
                })
            }
            Carrier::Folder {
                current,
                release,
                unit,
            } => {
                let previous = link_target(current)?;
                let candidate = folder(release)?;
                if Path::new(&previous).parent() != Path::new(&candidate).parent() {
                    return Err("keep both release folders under the same release directory");
                }
                io::effect(systemctl("is-active", unit).arg("--quiet"), READ)?;
                Ok(Snapshot {
                    previous,
                    candidate,
                    scope: String::new(),
                })
            }
        }
    }

    pub fn switch(&self, saved: &Snapshot, restoring: bool) -> Result<()> {
        let desired = if restoring {
            &saved.previous
        } else {
            &saved.candidate
        };
        match self.carrier {
            Carrier::Compose { file, service, .. } => {
                compose::switch(self.run, file, service, saved, self.id, restoring)
            }
            Carrier::K3s {
                deployment,
                container,
                ..
            } => {
                // Re-read before each recovery attempt. A metadata fence (even
                // if the old image is already present) invalidates an in-flight
                // candidate request whose client lost its acknowledgement.
                let attempts = if restoring { 3 } else { 1 };
                for attempt in 0..attempts {
                    if attempt > 0 {
                        std::thread::sleep(Duration::from_secs(1));
                    }
                    let observed = match self.kube_image(deployment, container, READ) {
                        Ok(observed) => observed,
                        Err(_) if attempt + 1 < attempts => continue,
                        Err(reason) => return Err(reason),
                    };
                    if observed.uid != saved.scope || !model::owns_slot(&observed.image, saved) {
                        return Err("deployment changed outside this rollout");
                    }
                    let patch = patch(&observed, container, desired, restoring.then_some(self.id));
                    if io::effect(
                        self.kube()?.args([
                            "patch",
                            "deployment",
                            deployment,
                            "--type=json",
                            "--patch",
                            &patch.to_string(),
                        ]),
                        READ,
                    )
                    .is_ok()
                    {
                        return Ok(());
                    }
                }
                Err("Kubernetes switch failed or timed out")
            }
            Carrier::Folder { current, unit, .. } => {
                if !model::owns_slot(&link_target(current)?, saved) {
                    return Err("release link changed outside this rollout");
                }
                folder(Path::new(desired))?;
                let parent = current.parent().ok_or("current link needs a parent")?;
                let side = if restoring { "previous" } else { "candidate" };
                let scratch = parent.join(format!(".shared-rollout-{}-{side}", self.id));
                match fs::read_link(&scratch) {
                    Ok(found) if found == Path::new(desired) => (),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                        std::os::unix::fs::symlink(desired, &scratch)
                            .map_err(|_| "cannot stage release link")?
                    }
                    _ => return Err("cannot safely reuse staged release link"),
                }
                fs::rename(&scratch, current).map_err(|_| "cannot switch release link")?;
                let synced = fs::File::open(parent)
                    .and_then(|dir| dir.sync_all())
                    .map_err(|_| "cannot make release link durable");
                if restoring {
                    // StartLimit applies to manual restarts too. Attempt the old
                    // release even if clearing the counters or fsync failed.
                    let _ = io::effect(&systemctl("reset-failed", unit), READ);
                } else {
                    synced?;
                }
                io::effect(&systemctl("restart", unit), SWITCH).and(synced)
            }
        }
    }

    pub fn ready(&self, saved: &Snapshot, desired: &str, ttl: Duration) -> bool {
        match self.carrier {
            Carrier::Compose { file, service, .. } => {
                compose::ready(self.run, file, service, saved, desired, ttl)
            }
            Carrier::K3s {
                deployment,
                container,
                ..
            } => {
                let deadline = std::time::Instant::now() + ttl;
                matches!(self.kube_image(deployment, container, ttl),
                    Ok(observed) if observed.uid == saved.scope && observed.image == desired)
                    && self.kube().is_ok_and(|mut cmd| {
                        io::effect(
                            cmd.args([
                                "rollout",
                                "status",
                                "deployment",
                                deployment,
                                "--timeout=5s",
                            ]),
                            deadline.saturating_duration_since(std::time::Instant::now()),
                        )
                        .is_ok()
                    })
            }
            Carrier::Folder { current, unit, .. } => {
                link_target(current).is_ok_and(|p| p == desired)
                    && io::effect(systemctl("is-active", unit).arg("--quiet"), ttl).is_ok()
            }
        }
    }

    fn kube(&self) -> Result<Command> {
        let Carrier::K3s {
            kubeconfig,
            context,
            namespace,
            ..
        } = self.carrier
        else {
            return Err("not a Kubernetes rollout");
        };
        let mut cmd = Command::new("kubectl");
        cmd.arg("--kubeconfig").arg(kubeconfig).args([
            &format!("--context={context}"),
            "--namespace",
            namespace,
            "--request-timeout=6s",
        ]);
        Ok(cmd)
    }

    fn kube_image(&self, deployment: &str, container: &str, ttl: Duration) -> Result<Deployment> {
        let value: Value = serde_json::from_str(&io::text(
            self.kube()?
                .args(["get", "deployment", deployment, "-o", "json"]),
            ttl,
        )?)
        .map_err(|_| "invalid Deployment read-back")?;
        deployment_image(&value, container)
            .ok_or("need a Deployment container pinned by registry digest")
    }
}

fn systemctl(action: &str, unit: &str) -> Command {
    let mut cmd = Command::new("systemctl");
    cmd.args(["--user", action, unit]);
    cmd
}

fn folder(path: &Path) -> Result<String> {
    let path = path
        .canonicalize()
        .map_err(|_| "release folder is unavailable")?;
    if !path.is_dir() {
        return Err("release target is not a folder");
    }
    path.to_str()
        .map(str::to_owned)
        .ok_or("release path is not UTF-8")
}

fn link_target(path: &Path) -> Result<String> {
    fs::read_link(path).map_err(|_| "current release must be a symlink")?;
    folder(path)
}

#[derive(Debug, PartialEq, Eq)]
struct Deployment {
    uid: String,
    version: String,
    at: usize,
    image: String,
    has_annotations: bool,
}

fn deployment_image(value: &Value, container: &str) -> Option<Deployment> {
    let uid = value["metadata"]["uid"]
        .as_str()
        .filter(|s| model::name(s))?;
    let version = value["metadata"]["resourceVersion"]
        .as_str()
        .filter(|s| !s.is_empty())?;
    let (at, spec) = value["spec"]["template"]["spec"]["containers"]
        .as_array()?
        .iter()
        .enumerate()
        .find(|(_, spec)| spec["name"].as_str() == Some(container))?;
    let image = spec["image"]
        .as_str()
        .filter(|s| model::registry_digest(s))?;
    Some(Deployment {
        uid: uid.into(),
        version: version.into(),
        at,
        image: image.into(),
        has_annotations: value["metadata"]["annotations"].is_object(),
    })
}

fn patch(observed: &Deployment, container: &str, to: &str, fence: Option<&str>) -> Value {
    let base = format!("/spec/template/spec/containers/{}", observed.at);
    let mut ops = vec![
        json!({"op":"test","path":"/metadata/uid","value":observed.uid}),
        json!({"op":"test","path":"/metadata/resourceVersion","value":observed.version}),
        json!({"op":"test","path":format!("{base}/name"),"value":container}),
        json!({"op":"test","path":format!("{base}/image"),"value":observed.image}),
        json!({"op":"replace","path":format!("{base}/image"),"value":to}),
    ];
    if let Some(id) = fence {
        if observed.has_annotations {
            ops.push(json!({"op":"add","path":"/metadata/annotations/shared-rollout.agent-herder~1restored","value":id}));
        } else {
            ops.push(json!({"op":"add","path":"/metadata/annotations","value":{"shared-rollout.agent-herder/restored":id}}));
        }
    }
    Value::Array(ops)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kubernetes_observations_and_guarded_patch() {
        let good = format!("repo/web@sha256:{}", "a".repeat(64));
        for (uid, named, image, version, valid) in [
            ("deploy-1", "web", &good[..], "12", true),
            ("", "web", &good, "12", false),
            ("deploy-1", "sidecar", &good, "12", false),
            ("deploy-1", "web", &good, "", false),
            ("deploy-1", "web", "repo/web:latest", "12", false),
        ] {
            let value = json!({"metadata":{"uid":uid,"resourceVersion":version},
            "spec":{"template":{"spec":{"containers":[
                {"name":"metrics", "image":"unrelated"}, {"name":named, "image":image}
            ]}}}});
            let observed = deployment_image(&value, "web");
            assert_eq!(observed.is_some(), valid);
            if let Some(mut observed) = observed {
                assert_eq!((observed.at, observed.image.as_str()), (1, good.as_str()));
                let candidate = patch(&observed, "web", "repo/web@other", None);
                assert_eq!(
                    candidate,
                    json!([
                        {"op":"test","path":"/metadata/uid","value":"deploy-1"},
                        {"op":"test","path":"/metadata/resourceVersion","value":"12"},
                        {"op":"test","path":"/spec/template/spec/containers/1/name","value":"web"},
                        {"op":"test","path":"/spec/template/spec/containers/1/image","value":good},
                        {"op":"replace","path":"/spec/template/spec/containers/1/image","value":"repo/web@other"}
                    ])
                );
                for (exists, path, value) in [
                    (
                        false,
                        "/metadata/annotations",
                        json!({"shared-rollout.agent-herder/restored":"42"}),
                    ),
                    (
                        true,
                        "/metadata/annotations/shared-rollout.agent-herder~1restored",
                        json!("42"),
                    ),
                ] {
                    observed.has_annotations = exists;
                    let restore = patch(&observed, "web", &good, Some("42"));
                    assert_eq!(restore[4]["value"], good);
                    assert_eq!(restore[5], json!({"op":"add","path":path,"value":value}));
                }
            }
        }
    }
}
