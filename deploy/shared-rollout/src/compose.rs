use crate::{
    io::{self, Result},
    model::{self, Snapshot},
};
use serde_json::Value;
use std::{
    path::Path,
    process::Command,
    time::{Duration, Instant},
};

const READ: Duration = Duration::from_secs(5);
const SWITCH: Duration = Duration::from_secs(90);

fn docker() -> Command {
    let mut command = Command::new("docker");
    // Caller and manager must use the same engine, regardless of their env.
    command.args(["--host", "unix:///var/run/docker.sock"]);
    command
}

fn compose(home: &Path, file: &Path, project: Option<&str>) -> Command {
    let mut cmd = docker();
    cmd.arg("compose")
        .arg("--project-directory")
        .arg(home)
        .arg("-f")
        .arg(file);
    if let Some(project) = project {
        cmd.args(["--project-name", project, "--env-file", "/dev/null"]);
    }
    cmd.current_dir(home);
    cmd
}

pub fn prepare(file: &Path, run: &Path) -> Result<()> {
    let parent = file.parent().ok_or("invalid Compose file path")?;
    // Resolve interpolation in the calling project (not the systemd manager).
    // Keep referenced env files as files rather than copying values from them.
    let value: Value = serde_json::from_str(&io::text(
        compose(parent, file, None).args(["config", "--no-env-resolution", "--format", "json"]),
        SWITCH,
    )?)
    .map_err(|_| "invalid rendered Compose model")?;
    io::write(&run.join("compose.json"), &value)
}

fn model(value: &Value, service: &str, image: &str) -> Result<(String, Value)> {
    let project = value["name"]
        .as_str()
        .filter(|s| model::name(s))
        .ok_or("missing Compose project")?;
    let mut value = value.clone();
    let target = value
        .get_mut("services")
        .and_then(|v| v.get_mut(service))
        .and_then(Value::as_object_mut)
        .ok_or("missing Compose service")?;
    target.remove("build");
    target.insert("image".into(), Value::String(image.into()));
    Ok((project.into(), value))
}

fn container(
    run: &Path,
    home: &Path,
    project: &str,
    service: &str,
    ttl: Duration,
) -> Result<Option<(String, bool)>> {
    let deadline = Instant::now() + ttl;
    let ps = io::text(
        compose(home, &run.join("compose.json"), Some(project))
            .args(["ps", "--all", "--quiet", service]),
        ttl,
    )?;
    let ids: Vec<_> = ps.split_whitespace().collect();
    let id = match ids.as_slice() {
        [] => return Ok(None),
        [id] => id,
        _ => return Err("Compose carrier needs exactly one replica"),
    };
    let info = io::text(
        docker().args([
            "inspect",
            "--type",
            "container",
            "--format",
            "{{.Image}} {{.State.Status}}",
            id,
        ]),
        deadline.saturating_duration_since(Instant::now()),
    )?;
    let (image, state) = info
        .trim()
        .split_once(' ')
        .ok_or("invalid container identity")?;
    if !model::image_id(image) {
        return Err("invalid container image ID");
    }
    Ok(Some((image.into(), state == "running")))
}

pub fn snapshot(run: &Path, file: &Path, service: &str, image: &str, id: &str) -> Result<Snapshot> {
    let config: Value = io::read(&run.join("compose.json"))?;
    let (project, candidate) = model(&config, service, image)?;
    let home = file.parent().ok_or("invalid Compose file path")?;
    let (old, running) =
        container(run, home, &project, service, READ)?.ok_or("no Compose predecessor")?;
    if !running {
        return Err("Compose predecessor is not running");
    }
    let (_, previous) = model(&config, service, &old)?;
    for (phase, reference, manifest) in [
        ("previous", old.as_str(), &previous),
        ("candidate", image, &candidate),
    ] {
        // Keep both local image IDs rooted by distinct tags; never repull a mutable tag.
        let tag = format!("shared-rollout-hold:{id}-{phase}");
        io::effect(docker().args(["image", "tag", reference, &tag]), READ)?;
        io::write(&run.join(format!("{phase}.json")), manifest)?;
    }
    Ok(Snapshot {
        previous: old,
        candidate: image.into(),
        scope: project,
    })
}

pub fn switch(
    run: &Path,
    file: &Path,
    service: &str,
    saved: &Snapshot,
    restoring: bool,
) -> Result<()> {
    let home = file.parent().ok_or("invalid Compose file path")?;
    if let Some((observed, _)) = container(run, home, &saved.scope, service, READ)?
        && !model::owns_slot(&observed, saved)
    {
        return Err("Compose service changed outside this rollout");
    }
    let phase = if restoring {
        "previous.json"
    } else {
        "candidate.json"
    };
    io::effect(
        compose(home, &run.join(phase), Some(&saved.scope)).args([
            "up",
            "--detach",
            "--no-build",
            "--pull",
            "never",
            "--no-deps",
            "--force-recreate",
            service,
        ]),
        SWITCH,
    )
}

pub fn ready(
    run: &Path,
    file: &Path,
    service: &str,
    saved: &Snapshot,
    expected: &str,
    ttl: Duration,
) -> bool {
    let Some(home) = file.parent() else {
        return false;
    };
    matches!(container(run, home, &saved.scope, service, ttl), Ok(Some((id, true))) if id == expected)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn model_replaces_only_the_requested_service_image() {
        let config = json!({"name":"fixture", "services":{
            "app":{"image":"mutable", "build":{"context":"/src"}, "env_file":["/secret/.env"]},
            "db":{"image":"unchanged", "build":{"context":"/db"}}
        }});
        for (value, service, works) in [
            (config.clone(), "app", true),
            (config.clone(), "missing", false),
            (json!({"name":"--flag","services":{"app":{}}}), "app", false),
        ] {
            let got = model(&value, service, "sha256:fixture");
            assert_eq!(got.is_ok(), works);
            if let Ok((project, got)) = got {
                assert_eq!(project, "fixture");
                assert_eq!(
                    got["services"]["app"],
                    json!({"image":"sha256:fixture","env_file":["/secret/.env"]})
                );
                assert_eq!(got["services"]["db"], value["services"]["db"]);
                assert_eq!(value["services"]["app"]["image"], "mutable");
            }
        }
    }
}
