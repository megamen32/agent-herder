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
                        eprintln!("codex capacity route {record}");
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
    let classified = classify_route(
        host.as_deref(),
        resolved.as_deref(),
        route.as_deref(),
        tun_flags_present,
    );
    json!({
        "utc": utc,
        "turn_id": turn_id,
        "provider": label(provider),
        "host": classified.host,
        "resolved_ip": classified.resolved_ip,
        "proxy_env_set": proxy_env_set,
        "vpn_interface_up": classified.vpn_interface_up,
        "route_dev": classified.route_dev,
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
mod tests {
    use super::*;

    #[test]
    fn capacity_spawn_decision_table() {
        for (started, expected) in [
            (true, CapacitySpawnDecision::Retain),
            (false, CapacitySpawnDecision::Release),
        ] {
            assert_eq!(capacity_spawn_decision(started), expected);
        }
    }

    #[test]
    fn capacity_failed_spawn_does_not_read_config() {
        let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
        let seen = Mutex::new(HashSet::from(["other".to_owned()]));
        let attempts = std::cell::Cell::new(0);
        let config_calls = std::cell::Cell::new(0);
        for _ in 0..2 {
            observe_with_launcher(&turn, &seen, |_| {
                launch_with_config(
                    || {
                        config_calls.set(config_calls.get() + 1);
                        ("http://fixture.invalid".to_owned(), false)
                    },
                    |_| {
                        attempts.set(attempts.get() + 1);
                        Err(std::io::Error::other("fixture spawn failure"))
                    },
                )
            });
        }
        assert_eq!(
            config_calls.get(),
            0,
            "a refused diagnostic spawn must not consume the recovery RPC budget"
        );
        assert_eq!(attempts.get(), 2);
        assert_eq!(*seen.lock().unwrap(), HashSet::from(["other".to_owned()]));
    }

    #[test]
    fn capacity_successful_spawn_receives_config_once_after_admission() {
        let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
        let seen = Mutex::new(HashSet::new());
        let events = std::cell::RefCell::new(Vec::new());
        let receiver = std::cell::RefCell::new(None);
        for _ in 0..2 {
            observe_with_launcher(&turn, &seen, |_| {
                launch_with_config(
                    || {
                        events.borrow_mut().push("config");
                        ("http://fixture.invalid".to_owned(), true)
                    },
                    |channel| {
                        events.borrow_mut().push("spawn");
                        *receiver.borrow_mut() = Some(channel);
                        Ok(())
                    },
                )
            });
        }
        assert_eq!(*events.borrow(), vec!["spawn", "config"]);
        assert_eq!(
            receiver.into_inner().unwrap().try_recv().unwrap(),
            ("http://fixture.invalid".to_owned(), true)
        );
        assert!(seen.lock().unwrap().contains("t1"));
    }

    #[test]
    fn capacity_disconnected_worker_does_not_release_successful_spawn() {
        let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
        let seen = Mutex::new(HashSet::new());
        let attempts = std::cell::Cell::new(0);
        let config_calls = std::cell::Cell::new(0);
        for _ in 0..2 {
            observe_with_launcher(&turn, &seen, |_| {
                launch_with_config(
                    || {
                        config_calls.set(config_calls.get() + 1);
                        ("http://fixture.invalid".to_owned(), false)
                    },
                    |receiver| {
                        attempts.set(attempts.get() + 1);
                        drop(receiver);
                        Ok(())
                    },
                )
            });
        }
        assert_eq!(attempts.get(), 1);
        assert_eq!(config_calls.get(), 1);
        assert!(seen.lock().unwrap().contains("t1"));
    }

    #[test]
    fn capacity_failed_spawn_can_be_observed_again() {
        let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
        let seen = Mutex::new(HashSet::from(["other".to_owned()]));
        let attempts = std::cell::Cell::new(0);
        for _ in 0..2 {
            observe_with_launcher(&turn, &seen, |_| {
                attempts.set(attempts.get() + 1);
                Err(std::io::Error::other("fixture spawn failure"))
            });
        }
        assert_eq!(attempts.get(), 2);
        assert_eq!(*seen.lock().unwrap(), HashSet::from(["other".to_owned()]));
    }

    #[test]
    fn capacity_successful_spawn_is_observed_once() {
        let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
        let seen = Mutex::new(HashSet::new());
        let attempts = std::cell::Cell::new(0);
        for _ in 0..2 {
            observe_with_launcher(&turn, &seen, |_| {
                attempts.set(attempts.get() + 1);
                Ok(())
            });
        }
        assert_eq!(attempts.get(), 1);
        assert!(seen.lock().unwrap().contains("t1"));
    }

    #[test]
    fn capacity_inflight_reservation_prevents_duplicate_launch() {
        let turn = json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}});
        let seen = Mutex::new(HashSet::new());
        let attempts = std::cell::Cell::new(0);
        observe_with_launcher(&turn, &seen, |_| {
            attempts.set(attempts.get() + 1);
            // Launch and configuration run after the reservation lock is released.
            assert!(seen.try_lock().is_ok());
            observe_with_launcher(&turn, &seen, |_| {
                attempts.set(attempts.get() + 1);
                Ok(())
            });
            Ok(())
        });
        assert_eq!(attempts.get(), 1);
        assert!(seen.lock().unwrap().contains("t1"));
    }

    #[test]
    fn capacity_admission_table() {
        let cases = [
            (
                "non-overload",
                json!({"id":"t1","error":{"codexErrorInfo":"usageLimitExceeded"}}),
                false,
                None,
            ),
            ("no-error", json!({"id":"t1"}), false, None),
            (
                "no-id",
                json!({"error":{"codexErrorInfo":"serverOverloaded"}}),
                false,
                None,
            ),
            (
                "numeric-id",
                json!({"id":7,"error":{"codexErrorInfo":"serverOverloaded"}}),
                false,
                None,
            ),
            (
                "seen",
                json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}}),
                true,
                None,
            ),
            (
                "camel",
                json!({"id":"t1","error":{"codexErrorInfo":"serverOverloaded"}}),
                false,
                Some("t1"),
            ),
            (
                "snake",
                json!({"id":"t1","error":{"codex_error_info":"server_overloaded"}}),
                false,
                Some("t1"),
            ),
            (
                "camel-presence-wins",
                json!({"id":"t1","error":{"codexErrorInfo":null,"codex_error_info":"serverOverloaded"}}),
                false,
                None,
            ),
            (
                "camel-code-wins",
                json!({"id":"t1","error":{"codexErrorInfo":"other","codex_error_info":"serverOverloaded"}}),
                false,
                None,
            ),
            (
                "empty-id",
                json!({"id":"","error":{"codexErrorInfo":"serverOverloaded"}}),
                false,
                Some(""),
            ),
            (
                "camel-snake-code",
                json!({"id":"t1","error":{"codexErrorInfo":"server_overloaded"}}),
                false,
                Some("t1"),
            ),
            (
                "snake-camel-code",
                json!({"id":"t1","error":{"codex_error_info":"serverOverloaded"}}),
                false,
                Some("t1"),
            ),
        ];
        for (name, turn, already_seen, expected) in cases {
            let seen = if already_seen {
                HashSet::from(["t1".to_owned()])
            } else {
                HashSet::new()
            };
            let decision =
                expected.map_or(CapacityObservation::Ignore, CapacityObservation::Observe);
            assert_eq!(
                capacity_observation_decision(&turn, &seen),
                decision,
                "{name}"
            );
        }
    }

    #[test]
    fn capacity_endpoint_host_table() {
        for (endpoint, expected) in [
            ("bad url", None),
            ("", None),
            ("ftp://example.test/x", None),
            ("http://localhost:19090/v1", Some("localhost")),
            ("https://example.test/x", Some("example.test")),
        ] {
            assert_eq!(endpoint_host(endpoint).as_deref(), expected, "{endpoint:?}");
        }
    }

    #[test]
    fn capacity_route_classification_table() {
        for (name, host, ip, device, tun_flags_present, vpn) in [
            ("no-host", None, None, None, false, None),
            ("dns-failure", Some("api.example"), None, None, false, None),
            (
                "no-route",
                Some("api.example"),
                Some("203.0.113.8"),
                None,
                false,
                None,
            ),
            (
                "no-device",
                Some("api.example"),
                Some("203.0.113.8"),
                None,
                true,
                None,
            ),
            (
                "wireguard",
                Some("api.example"),
                Some("203.0.113.8"),
                Some("wg0"),
                false,
                Some(true),
            ),
            (
                "tun",
                Some("api.example"),
                Some("203.0.113.8"),
                Some("tun0"),
                false,
                Some(true),
            ),
            (
                "tap",
                Some("api.example"),
                Some("203.0.113.8"),
                Some("tap0"),
                false,
                Some(true),
            ),
            (
                "tailscale",
                Some("api.example"),
                Some("203.0.113.8"),
                Some("tailscale0"),
                false,
                Some(true),
            ),
            (
                "utun",
                Some("api.example"),
                Some("203.0.113.8"),
                Some("utun0"),
                false,
                Some(true),
            ),
            (
                "ethernet",
                Some("api.example"),
                Some("203.0.113.8"),
                Some("eth0"),
                false,
                Some(false),
            ),
            (
                "unknown-device",
                Some("api.example"),
                Some("203.0.113.8"),
                Some("mystery0"),
                false,
                Some(false),
            ),
            (
                "tun-flags",
                Some("api.example"),
                Some("203.0.113.8"),
                Some("mystery0"),
                true,
                Some(true),
            ),
            (
                "case-sensitive",
                Some("api.example"),
                Some("203.0.113.8"),
                Some("WG0"),
                false,
                Some(false),
            ),
        ] {
            assert_eq!(
                classify_route(host, ip, device, tun_flags_present),
                RouteClassification {
                    host,
                    resolved_ip: ip,
                    route_dev: device,
                    vpn_interface_up: vpn
                },
                "{name}",
            );
        }
    }

    #[test]
    fn diagnostic_resolves_host_and_has_utc_timestamp() {
        let record = diagnostic("turn", "custom", "http://localhost:19090/v1", false);
        assert_eq!(record["provider"], "custom");
        assert_eq!(record["host"], "localhost");
        assert!(record["resolved_ip"].is_string());
        assert!(record["route_dev"].is_string());
        assert!(
            record["utc"]
                .as_str()
                .is_some_and(|value| value.ends_with('Z'))
        );
    }
}
