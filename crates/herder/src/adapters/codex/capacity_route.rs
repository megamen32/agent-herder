use std::{
    collections::HashSet,
    net::ToSocketAddrs,
    process::Command,
    sync::{Mutex, OnceLock},
};

use chrono::Utc;
use serde_json::{Value, json};

static OBSERVED_FAILURES: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

pub(super) fn observe(turn: &Value, provider: &str, config: impl FnOnce() -> Option<Value>) {
    let error = &turn["error"];
    let code = error
        .get("codexErrorInfo")
        .or_else(|| error.get("codex_error_info"))
        .and_then(Value::as_str);
    if !matches!(code, Some("serverOverloaded" | "server_overloaded")) {
        return;
    }
    let Some(turn_id) = turn["id"].as_str() else {
        return;
    };
    let seen = OBSERVED_FAILURES.get_or_init(|| Mutex::new(HashSet::new()));
    let Ok(mut seen) = seen.lock() else { return };
    if !seen.insert(turn_id.to_owned()) {
        return;
    }
    drop(seen);

    let provider = provider.to_owned();
    let endpoint = config()
        .as_ref()
        .and_then(|c| c["base_url"].as_str())
        .unwrap_or_default()
        .to_owned();
    let proxy_env_set = proxy_env_set();
    let turn_id = turn_id.to_owned();
    let _ = std::thread::Builder::new()
        .name("capacity-route".into())
        .spawn(move || {
            let record = diagnostic(&turn_id, &provider, &endpoint, proxy_env_set);
            eprintln!("codex capacity route {record}");
        });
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
    let url = reqwest::Url::parse(endpoint)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"));
    let host = url.as_ref().and_then(|url| url.host_str());
    let resolved = host
        .and_then(|host| (host, 0).to_socket_addrs().ok())
        .and_then(|mut addresses| addresses.next())
        .map(|address| address.ip().to_string());
    let route = resolved.as_deref().and_then(route_for);
    json!({
        "utc": Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "turn_id": turn_id,
        "provider": label(provider),
        "host": host,
        "resolved_ip": resolved,
        "proxy_env_set": proxy_env_set,
        "vpn_interface_up": route.as_deref().map(|dev| {
            let path = std::path::Path::new("/sys/class/net").join(dev);
            path.join("tun_flags").exists() || ["wg", "tun", "tap", "tailscale", "utun"].iter().any(|prefix| dev.starts_with(prefix))
        }),
        "route_dev": route,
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

    #[test]
    fn invalid_route_is_fail_open() {
        let record = diagnostic("turn", "bad/provider", "bad url", false);
        assert!(record["resolved_ip"].is_null());
        assert!(record["route_dev"].is_null());
    }
}
