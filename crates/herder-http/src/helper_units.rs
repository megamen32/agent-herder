//! Local, installer-owned user units. No remote host or arbitrary unit names
//! enter systemctl, and the machines page never claims a desired state is real.
use axum::{
    Json, Router,
    extract::{Path as RoutePath, State},
    http::{StatusCode, header},
    response::IntoResponse,
    routing::{get, put},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{process::Command, sync::Mutex};

const PREFIX: &str = "herder-helper-";
const MARKER: &str = "# Managed by Agent Herder: helper unit";
const SHOW: &str = "--property=LoadState,FragmentPath,UnitFileState,ActiveState,Result,ExecMainStartTimestamp,ConditionResult";

#[derive(Default)]
struct Entry {
    service: Option<PathBuf>,
    timer: Option<PathBuf>,
}

struct Helper {
    id: String,
    label: String,
    service: PathBuf,
    timer: Option<PathBuf>,
    configured: bool,
}

impl Helper {
    fn switch(&self) -> &Path {
        self.timer.as_deref().unwrap_or(&self.service)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Reading {
    id: String,
    label: String,
    configured: bool,
    enabled: Option<bool>,
    active: Option<bool>,
    last_run: Option<String>,
    last_result: Option<String>,
    fault: Option<String>,
}

struct Observation {
    reading: Reading,
    switch_active: Option<bool>,
}

impl Observation {
    fn confirms(&self, desired: bool) -> bool {
        self.reading.enabled == Some(desired)
            && self.switch_active == Some(desired)
            && (desired || self.reading.active == Some(false))
    }
}

fn member(name: &str) -> Option<(&str, &str)> {
    let (id, suffix) = name.strip_prefix(PREFIX)?.rsplit_once('.')?;
    if id.is_empty()
        || id.starts_with('-')
        || !id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        || !matches!(suffix, "service" | "timer")
    {
        return None;
    }
    Some((id, suffix))
}

fn managed_label(text: &str) -> Option<&str> {
    let mut lines = text.lines();
    if lines.next()? != MARKER {
        return None;
    }
    lines.find_map(|line| line.strip_prefix("Description=").filter(|s| !s.is_empty()))
}

fn property<'a>(data: &'a str, key: &str) -> Option<&'a str> {
    data.lines().find_map(|line| {
        let (name, value) = line.split_once('=')?;
        (name == key && !value.is_empty() && value != "n/a").then_some(value)
    })
}

fn verified<'a>(data: Option<&'a str>, file: &Path) -> Option<&'a str> {
    let data = data?;
    (property(data, "LoadState") == Some("loaded")
        && Path::new(property(data, "FragmentPath")?) == file)
        .then_some(data)
}

fn active(data: &str) -> Option<bool> {
    match property(data, "ActiveState")? {
        "active" | "reloading" | "refreshing" => Some(true),
        "inactive" | "failed" => Some(false),
        _ => None,
    }
}

fn observe(helper: &Helper, service: Option<&str>, timer: Option<&str>) -> Observation {
    let service = verified(service, &helper.service);
    let switch = match &helper.timer {
        Some(path) => verified(timer, path),
        None => service,
    };
    let enabled = match service
        .and(switch)
        .and_then(|d| property(d, "UnitFileState"))
    {
        Some("enabled" | "enabled-runtime") => Some(true),
        Some("disabled") => Some(false),
        _ => None,
    };
    let last_run = service.and_then(|d| property(d, "ExecMainStartTimestamp"));
    let result = service.and_then(|d| property(d, "Result"));
    let fault = if enabled.is_none() || service.is_none() {
        Some("unit_unavailable")
    } else if let Some(fault) = result.filter(|r| *r != "success") {
        Some(fault)
    } else if switch.and_then(|d| property(d, "ConditionResult")) == Some("no")
        && enabled == Some(true)
    {
        Some("condition_failed")
    } else if enabled == Some(true) && switch.and_then(active) == Some(false) {
        Some("not_running")
    } else {
        None
    };
    Observation {
        reading: Reading {
            id: helper.id.clone(),
            label: helper.label.clone(),
            configured: helper.configured,
            enabled,
            active: service.and_then(active),
            last_run: last_run.map(str::to_owned),
            last_result: last_run.and(result).map(str::to_owned),
            fault: fault.map(str::to_owned),
        },
        switch_active: switch.and_then(active),
    }
}

#[derive(Clone)]
pub(super) struct Units {
    config: PathBuf,
    systemctl: PathBuf,
    switches: Arc<Mutex<()>>,
}

impl Units {
    fn new(config: PathBuf, systemctl: PathBuf) -> Self {
        Self {
            config,
            systemctl,
            switches: Arc::new(Mutex::new(())),
        }
    }

    pub(super) fn for_home(home: &Path) -> Self {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        Self::new(config, "/usr/bin/systemctl".into())
    }

    fn helpers(&self) -> io::Result<Vec<Helper>> {
        if !cfg!(target_os = "linux") {
            return Ok(Vec::new());
        }
        let dir = self.config.join("systemd/user");
        let files = match fs::read_dir(dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            result => result?,
        };
        let mut entries = BTreeMap::<String, Entry>::new();
        for file in files {
            let file = file?;
            let name = file.file_name();
            let Some((id, suffix)) = name.to_str().and_then(member) else {
                continue;
            };
            if !file.file_type()?.is_file() {
                continue;
            }
            let entry = entries.entry(id.to_owned()).or_default();
            if suffix == "service" {
                entry.service = Some(file.path());
            } else {
                entry.timer = Some(file.path());
            }
        }
        let settings = self.config.join("agent-herder/helpers");
        let mut helpers = Vec::new();
        for (id, entry) in entries {
            let Some(service) = entry.service else {
                continue;
            };
            let unit = fs::read_to_string(&service)?;
            let Some(label) = managed_label(&unit) else {
                continue;
            };
            // Do not fall back to enabling the service of an incomplete timer pair.
            if let Some(path) = &entry.timer
                && managed_label(&fs::read_to_string(path)?).is_none()
            {
                continue;
            }
            let configured = settings.join(format!("{id}.env")).is_file();
            helpers.push(Helper {
                id,
                label: label.to_owned(),
                service,
                timer: entry.timer,
                configured,
            });
        }
        Ok(helpers)
    }

    async fn call(&self, args: &[&str], seconds: u64) -> Option<String> {
        let mut command = Command::new(&self.systemctl);
        command
            .env("LC_ALL", "C")
            .env("TZ", "UTC")
            .args(["--user", "--no-pager", "--no-ask-password"])
            .args(args)
            .kill_on_drop(true);
        let output = tokio::time::timeout(Duration::from_secs(seconds), command.output())
            .await
            .ok()?
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    async fn show(&self, path: &Path) -> Option<String> {
        self.call(&["show", SHOW, path.file_name()?.to_str()?], 5)
            .await
    }

    async fn read(&self, helper: &Helper) -> Observation {
        let (service, timer) = tokio::join!(self.show(&helper.service), async {
            match &helper.timer {
                Some(timer) => self.show(timer).await,
                None => None,
            }
        });
        observe(helper, service.as_deref(), timer.as_deref())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Requested {
    enabled: bool,
}

async fn list(State(units): State<Units>) -> Result<Json<Vec<Reading>>, StatusCode> {
    let helpers = units
        .helpers()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let observed =
        futures_util::future::join_all(helpers.iter().map(|helper| units.read(helper))).await;
    Ok(Json(
        observed.into_iter().map(|entry| entry.reading).collect(),
    ))
}

async fn set(
    State(units): State<Units>,
    RoutePath(id): RoutePath<String>,
    Json(input): Json<Requested>,
) -> impl IntoResponse {
    let _guard = units.switches.lock().await;
    let Ok(helpers) = units.helpers() else {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let Some(helper) = helpers.iter().find(|helper| helper.id == id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let before = units.read(helper).await;
    if before.confirms(input.enabled) {
        return Json(before.reading).into_response();
    }
    if before.reading.enabled.is_none() || (input.enabled && !helper.configured) {
        return (StatusCode::CONFLICT, Json(before.reading)).into_response();
    }

    let Some(target) = helper.switch().file_name().and_then(|s| s.to_str()) else {
        return StatusCode::CONFLICT.into_response();
    };
    let verb = if input.enabled { "enable" } else { "disable" };
    let _ = units.call(&[verb, "--now", target], 25).await;
    if !input.enabled
        && helper.timer.is_some()
        && let Some(service) = helper.service.file_name().and_then(|s| s.to_str())
    {
        // Stopping the timer alone does not stop a job it already launched.
        let _ = units.call(&["stop", service], 25).await;
    }
    let after = units.read(helper).await;
    let status = if after.confirms(input.enabled) {
        StatusCode::OK
    } else {
        StatusCode::CONFLICT
    };
    (status, Json(after.reading)).into_response()
}

pub(super) fn routes(units: Units) -> Router {
    Router::new()
        .route("/api/fleet/helpers", get(list))
        .route("/api/fleet/helpers/{id}", put(set))
        .layer(axum::middleware::map_response(
            |mut response: axum::response::Response| async move {
                response.headers_mut().insert(
                    header::CACHE_CONTROL,
                    header::HeaderValue::from_static("no-store"),
                );
                response
            },
        ))
        .with_state(units)
}

#[cfg(all(test, target_os = "linux"))]
mod http_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_only_installed_helper_unit_names() {
        assert_eq!(
            member("herder-helper-test-2.service"),
            Some(("test-2", "service"))
        );
        assert_eq!(
            member("herder-helper-test-2.timer"),
            Some(("test-2", "timer"))
        );
        for invalid in [
            "a.service",
            "herder-helper-../a.service",
            "herder-helper--a.timer",
            "herder-helper-a.socket",
        ] {
            assert_eq!(member(invalid), None);
        }
    }

    #[test]
    fn reads_description_only_from_a_marked_file() {
        assert_eq!(
            managed_label(&format!("{MARKER}\n[Unit]\nDescription=My helper\n")),
            Some("My helper")
        );
        assert_eq!(managed_label("[Unit]\nDescription=Foreign"), None);
    }

    #[test]
    fn accepts_only_verified_units_and_distinguishes_pending_from_off() {
        let helper = Helper {
            id: "sample".into(),
            label: "Example".into(),
            service: "/user/real".into(),
            timer: None,
            configured: true,
        };
        let wrong = "LoadState=loaded\nFragmentPath=/tmp/other\nUnitFileState=enabled\nActiveState=active\n";
        assert_eq!(observe(&helper, Some(wrong), None).reading.enabled, None);
        let pending = "LoadState=loaded\nFragmentPath=/user/real\nUnitFileState=disabled\nActiveState=deactivating\n";
        let reading = observe(&helper, Some(pending), None);
        assert_eq!(reading.reading.last_run, None);
        assert!(!reading.confirms(false));
        let stopped = pending.replace("deactivating", "inactive");
        assert!(observe(&helper, Some(&stopped), None).confirms(false));
    }
}
