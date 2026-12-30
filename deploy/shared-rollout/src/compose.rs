use crate::{
    io::{self, Result},
    model::{self, Snapshot},
};
use serde::Deserialize;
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

const ROLLOUT_LABEL: &str = "io.agent-herder.shared-rollout";

fn model(value: &Value, service: &str, image: &str, rollout: &str) -> Result<(String, Value)> {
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
    target
        .entry("labels")
        .or_insert_with(|| Value::Object(Default::default()))
        .as_object_mut()
        .ok_or("invalid Compose service labels")?
        .insert(ROLLOUT_LABEL.into(), Value::String(rollout.into()));
    Ok((project.into(), value))
}

#[derive(Debug, Deserialize)]
struct Container {
    id: String,
    name: String,
    image: String,
    state: String,
    number: String,
    replace: Option<String>,
    rollout: Option<String>,
}

fn containers(
    run: &Path,
    home: &Path,
    project: &str,
    service: &str,
    ttl: Duration,
) -> Result<Vec<Container>> {
    let deadline = Instant::now() + ttl;
    let ps = io::text(
        compose(home, &run.join("compose.json"), Some(project))
            .args(["ps", "--all", "--quiet", service]),
        ttl,
    )?;
    let ids: Vec<_> = ps.split_whitespace().collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    if ids.len() > 2 {
        return Err("Compose carrier needs exactly one replica");
    }
    // Read only identity/Compose labels, never the container environment.
    let format = concat!(
        r#"{"id":{{json .Id}},"name":{{json .Name}},"image":{{json .Image}},"state":{{json .State.Status}},"#,
        r#""number":{{json (index .Config.Labels "com.docker.compose.container-number")}},"#,
        r#""replace":{{json (index .Config.Labels "com.docker.compose.replace")}},"#,
        r#""rollout":{{json (index .Config.Labels "io.agent-herder.shared-rollout")}}}"#,
    );
    let info = io::text(
        docker()
            .args(["inspect", "--type", "container", "--format", format])
            .args(&ids),
        deadline.saturating_duration_since(Instant::now()),
    )?;
    let observed: Vec<Container> = info
        .lines()
        .map(serde_json::from_str)
        .collect::<std::result::Result<_, _>>()
        .map_err(|_| "invalid container identity")?;
    if observed.len() != ids.len() || observed.iter().any(|c| !model::image_id(&c.image)) {
        return Err("invalid container identity");
    }
    Ok(observed)
}

// Compose v2 creates "<predecessor ID prefix>_<final name>" before stopping the
// predecessor. Only discard a never-started replacement from this run of the
// same replica. An additional real or unrelated container is not ours to change.
fn replacement_of(old: &Container, temp: &Container, service: &str, id: &str) -> bool {
    let Some((prefix, final_name)) = temp.name.strip_prefix('/').and_then(|s| s.split_once('_'))
    else {
        return false;
    };
    let old_name = old.name.strip_prefix('/');
    // A previous interruption may have left the survivor under its temp name.
    let old_temp_name = (old.rollout.as_deref() == Some(id))
        .then(|| old_name.and_then(|s| s.get(12..)?.strip_prefix('_')))
        .flatten();
    old.id.get(..12) == Some(prefix)
        && (old_name == Some(final_name) || old_temp_name == Some(final_name))
        && temp.state == "created"
        && temp.rollout.as_deref() == Some(id)
        && temp.number == old.number
        && temp.number.parse::<u32>().is_ok_and(|n| n > 0)
        && temp.replace.as_deref().is_some_and(|replace| {
            replace == final_name || replace == format!("{service}-{}", temp.number)
        })
}

fn extra_to_remove<'a>(
    observed: &'a [Container],
    saved: &Snapshot,
    service: &str,
    id: &str,
    restoring: bool,
) -> Result<Option<&'a str>> {
    if observed.iter().any(|c| !model::owns_slot(&c.image, saved)) {
        return Err("Compose service changed outside this rollout");
    }
    match observed {
        [] | [_] => Ok(None),
        [a, b] if restoring && replacement_of(a, b, service, id) => Ok(Some(&b.id)),
        [a, b] if restoring && replacement_of(b, a, service, id) => Ok(Some(&a.id)),
        _ => Err("Compose carrier needs exactly one replica; no matching interrupted recreate"),
    }
}

pub fn snapshot(run: &Path, file: &Path, service: &str, image: &str, id: &str) -> Result<Snapshot> {
    let config: Value = io::read(&run.join("compose.json"))?;
    let (project, candidate) = model(&config, service, image, id)?;
    let home = file.parent().ok_or("invalid Compose file path")?;
    let observed = containers(run, home, &project, service, READ)?;
    let [old] = observed.as_slice() else {
        return Err("Compose carrier needs exactly one predecessor");
    };
    if old.state != "running" {
        return Err("Compose predecessor is not running");
    }
    let old = &old.image;
    let (_, previous) = model(&config, service, old, id)?;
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
        previous: old.clone(),
        candidate: image.into(),
        scope: project,
    })
}

pub fn switch(
    run: &Path,
    file: &Path,
    service: &str,
    saved: &Snapshot,
    id: &str,
    restoring: bool,
) -> Result<()> {
    let home = file.parent().ok_or("invalid Compose file path")?;
    let observed = containers(run, home, &saved.scope, service, READ)?;
    if let Some(extra) = extra_to_remove(&observed, saved, service, id, restoring)? {
        // Do not force removal (it may have started since the read), and keep
        // all volumes. The subsequent Compose recreate inherits the survivor's.
        io::effect(docker().args(["container", "rm", extra]), READ)?;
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
    containers(run, home, &saved.scope, service, ttl).is_ok_and(|observed| {
        matches!(observed.as_slice(), [c] if c.image == expected && c.state == "running")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_removes_this_runs_interrupted_replacement_during_recovery() {
        let saved = Snapshot {
            previous: "old".into(),
            candidate: "new".into(),
            scope: "project".into(),
        };
        for (case, expected) in [
            ("interrupted", Ok(Some("staged"))),
            ("reverse_order", Ok(Some("staged"))),
            ("interrupted_again", Ok(Some("staged"))),
            ("custom_name", Ok(Some("staged"))),
            ("interrupted_restore", Ok(Some("staged"))),
            ("alone", Ok(None)),
            ("empty", Ok(None)),
            (
                "forward",
                Err("Compose carrier needs exactly one replica; no matching interrupted recreate"),
            ),
            (
                "running_extra",
                Err("Compose carrier needs exactly one replica; no matching interrupted recreate"),
            ),
            (
                "scaled",
                Err("Compose carrier needs exactly one replica; no matching interrupted recreate"),
            ),
            (
                "wrong_id",
                Err("Compose carrier needs exactly one replica; no matching interrupted recreate"),
            ),
            (
                "wrong_replace",
                Err("Compose carrier needs exactly one replica; no matching interrupted recreate"),
            ),
            (
                "wrong_run",
                Err("Compose carrier needs exactly one replica; no matching interrupted recreate"),
            ),
            (
                "unrelated_image",
                Err("Compose service changed outside this rollout"),
            ),
        ] {
            let mut old = Container {
                id: "0123456789ab0123456789ab".into(),
                name: "/project-app-1".into(),
                image: "old".into(),
                state: "running".into(),
                number: "1".into(),
                replace: None,
                rollout: None,
            };
            let mut temp = Container {
                id: "staged".into(),
                name: "/0123456789ab_project-app-1".into(),
                image: "new".into(),
                state: "created".into(),
                number: "1".into(),
                replace: Some("app-1".into()),
                rollout: Some("run-1".into()),
            };
            match case {
                "interrupted_again" => {
                    old.name = "/bbbbbbbbbbbb_project-app-1".into();
                    old.rollout = Some("run-1".into());
                }
                "custom_name" => {
                    old.name = "/custom".into();
                    temp.name = "/0123456789ab_custom".into();
                    temp.replace = Some("custom".into());
                }
                "interrupted_restore" => {
                    old.image = "new".into();
                    temp.image = "old".into();
                }
                "running_extra" => temp.state = "running".into(),
                "scaled" => temp.number = "2".into(),
                "wrong_id" => temp.name = "/344444444444_project-app-1".into(),
                "wrong_replace" => temp.replace = Some("another-app".into()),
                "wrong_run" => temp.rollout = Some("someone-else".into()),
                "unrelated_image" => temp.image = "third".into(),
                _ => {}
            }
            let containers = match case {
                "reverse_order" => vec![temp, old],
                "alone" => vec![old],
                "empty" => vec![],
                _ => vec![old, temp],
            };
            assert_eq!(
                extra_to_remove(&containers, &saved, "app", "run-1", case != "forward"),
                expected,
                "{case}"
            );
        }
    }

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
            let got = model(&value, service, "sha256:fixture", "run-1");
            assert_eq!(got.is_ok(), works);
            if let Ok((project, got)) = got {
                assert_eq!(project, "fixture");
                assert_eq!(
                    got["services"]["app"],
                    json!({"image":"sha256:fixture","env_file":["/secret/.env"],
                    "labels":{"io.agent-herder.shared-rollout":"run-1"}})
                );
                assert_eq!(got["services"]["db"], value["services"]["db"]);
                assert_eq!(value["services"]["app"]["image"], "mutable");
            }
        }
    }
}
