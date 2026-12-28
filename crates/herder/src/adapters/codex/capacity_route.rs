use std::{
    collections::HashSet,
    net::ToSocketAddrs,
    process::Command,
    sync::{
        Mutex, OnceLock,
        mpsc::{self, Receiver},
    },
};

use chrono::Utc;
use serde_json::{Value, json};

static OBSERVED_FAILURES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

#[derive(Debug, Eq, PartialEq)]
enum CapacityObservation<'a> {
    Ignore,
    Observe(&'a str),
}

fn capacity_observation_decision<'a>(
    turn: &'a Value,
    seen: &HashSet<String>,
) -> CapacityObservation<'a> {
    let error = &turn["error"];
    let code = error
        .get("codexErrorInfo")
        .or_else(|| error.get("codex_error_info"))
        .and_then(Value::as_str);
    if !matches!(code, Some("serverOverloaded" | "server_overloaded")) {
        return CapacityObservation::Ignore;
    }
    let Some(turn_id) = turn["id"].as_str() else {
        return CapacityObservation::Ignore;
    };
    if seen.contains(turn_id) {
        CapacityObservation::Ignore
    } else {
        CapacityObservation::Observe(turn_id)
    }
}

fn endpoint_host(endpoint: &str) -> Option<String> {
    reqwest::Url::parse(endpoint)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .and_then(|url| url.host_str().map(str::to_owned))
}

#[derive(Debug, Eq, PartialEq)]
struct RouteClassification<'a> {
    host: Option<&'a str>,
    resolved_ip: Option<&'a str>,
    route_dev: Option<&'a str>,
    vpn_interface_up: Option<bool>,
}

fn classify_route<'a>(
    host: Option<&'a str>,
    resolved_ip: Option<&'a str>,
    route_device: Option<&'a str>,
    tun_flags_present: bool,
) -> RouteClassification<'a> {
    RouteClassification {
        host,
        resolved_ip,
        route_dev: route_device,
        vpn_interface_up: route_device.map(|device| {
            tun_flags_present
                || ["wg", "tun", "tap", "tailscale", "utun"]
                    .iter()
                    .any(|prefix| device.starts_with(prefix))
        }),
    }
}

pub(super) fn observe(turn: &Value, provider: &str, config: impl FnOnce() -> Option<Value>) {
    let seen = OBSERVED_FAILURES.get_or_init(|| Mutex::new(HashSet::new()));
    observe_with_launcher(turn, seen, |turn_id| {
        let provider = provider.to_owned();
        launch_with_config(
            || {
                let endpoint = config()
                    .as_ref()
                    .and_then(|c| c["base_url"].as_str())
                    .unwrap_or_default()
                    .to_owned();
                (endpoint, proxy_env_set())
            },
            |receiver| {
                std::thread::Builder::new()
                    .name("capacity-route".into())
                    .spawn(move || {
                        let Ok((endpoint, proxy_env_set)) = receiver.recv() else {
                            return;
                        };
                        let record = diagnostic(&turn_id, &provider, &endpoint, proxy_env_set);
                        crate::qlog!("codex capacity route {record}");
                    })
                    .map(|_| ())
            },
        )
    });
}

fn launch_with_config(
    config: impl FnOnce() -> (String, bool),
    spawn: impl FnOnce(Receiver<(String, bool)>) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let (sender, receiver) = mpsc::sync_channel(1);
    // Configuration may share the recovery RPC deadline; refused spawns must not read it.
    spawn(receiver)?;
    let payload = config();
    // A worker that disconnected after admission does not make the spawn retryable.
    let _ = sender.send(payload);
    Ok(())
}

#[derive(Debug, Eq, PartialEq)]
enum CapacitySpawnDecision {
    Retain,
    Release,
}

fn capacity_spawn_decision(started: bool) -> CapacitySpawnDecision {
    if started {
        CapacitySpawnDecision::Retain
    } else {
        CapacitySpawnDecision::Release
    }
}

fn observe_with_launcher(
    turn: &Value,
    seen: &Mutex<HashSet<String>>,
    launch: impl FnOnce(String) -> std::io::Result<()>,
) {
    let turn_id = {
        let Ok(mut seen) = seen.lock() else { return };
        match capacity_observation_decision(turn, &seen) {
            CapacityObservation::Ignore => return,
            CapacityObservation::Observe(turn_id) => {
                let turn_id = turn_id.to_owned();
                seen.insert(turn_id.clone());
                turn_id
            }
        }
    };
    let started = launch(turn_id.clone()).is_ok();
    match capacity_spawn_decision(started) {
        CapacitySpawnDecision::Retain => {}
        CapacitySpawnDecision::Release => {
            if let Ok(mut seen) = seen.lock() {
                seen.remove(&turn_id);
            }
        }
    }
}

fn proxy_env_set() -> bool {
    [
        "http_proxy",
        "HTTP_PROXY",
        "https_proxy",
        "HTTPS_PROXY",
        "all_proxy",
        "ALL_PROXY",
    ]
    .iter()
    .any(|key| std::env::var_os(key).is_some_and(|value| !value.is_empty()))
}

fn label(value: &str) -> Option<&str> {
    (!value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
    .then_some(value)
}

/// Pure: builds the diagnostic record from observations passed in by the caller.
fn diagnostic_record(
    observation: DiagnosticObservation<'_>,
) -> Value {
    let host = endpoint_host(observation.endpoint);
    let classified = classify_route(
        host.as_deref(),
        observation.resolved,
        observation.route,
        observation.tun_flags_present,
    );
    json!({
        "utc": observation.utc,
        "turn_id": observation.turn_id,
        "provider": label(observation.provider),
        "host": classified.host,
        "resolved_ip": classified.resolved_ip,
        "proxy_env_set": observation.proxy_env_set,
        "vpn_interface_up": classified.vpn_interface_up,
        "route_dev": classified.route_dev,
    })
}

/// Observations gathered by the shell (DNS, routing table, sysfs, clock).
struct DiagnosticObservation<'a> {
    turn_id: &'a str,
    provider: &'a str,
    endpoint: &'a str,
    proxy_env_set: bool,
    resolved: Option<&'a str>,
    route: Option<&'a str>,
    tun_flags_present: bool,
    utc: &'a str,
}

fn diagnostic(turn_id: &str, provider: &str, endpoint: &str, proxy_env_set: bool) -> Value {
    let host = endpoint_host(endpoint);
    let resolved = host
        .as_deref()
        .and_then(|host| (host, 0).to_socket_addrs().ok())
        .and_then(|mut addresses| addresses.next())
        .map(|address| address.ip().to_string());
    let route = resolved.as_deref().and_then(route_for);
    let utc = Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let tun_flags_present = route.as_deref().is_some_and(|device| {
        std::path::Path::new("/sys/class/net")
            .join(device)
            .join("tun_flags")
            .exists()
    });
    diagnostic_record(DiagnosticObservation {
        turn_id,
        provider,
        endpoint,
        proxy_env_set,
        resolved: resolved.as_deref(),
        route: route.as_deref(),
        tun_flags_present,
        utc: &utc,
    })
}

fn route_for(ip: &str) -> Option<String> {
    let output = Command::new("ip")
        .args(["route", "get", ip])
        .output()
        .ok()?;
    let words = String::from_utf8_lossy(&output.stdout);
    let position = words.split_whitespace().position(|word| word == "dev")?;
    label(words.split_whitespace().nth(position + 1)?).map(str::to_owned)
}

#[cfg(test)]
#[path = "capacity_route_tests.rs"]
mod tests;
