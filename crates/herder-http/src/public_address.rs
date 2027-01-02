//! Publish an operator-prepared, local MCP-only TLS endpoint using BezHook.
use std::{
    ffi::OsString,
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use serde::Deserialize;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::{Child, Command},
    sync::watch,
};

const SHARED_DOMAIN: &str = "t.became.bezrabotnyi.com";
const READY_LIMIT: u64 = 1024;
const READY_TIMEOUT: Duration = Duration::from_secs(25);
const RETRY_DELAY: Duration = Duration::from_secs(30);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

struct Plan {
    sub: String,
    domain: String,
    public_port: u16,
    local_port: u16,
    origin: String,
}

struct Publisher {
    plan: Plan,
    binary: OsString,
    own_config: Option<PathBuf>,
    identity_dir: PathBuf,
    environment: Vec<(&'static str, OsString)>,
}

#[derive(Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    ConfigurationError,
    Starting,
    Registered,
    Retrying,
    Stopped,
}

#[derive(Clone)]
pub(crate) struct Status {
    rx: watch::Receiver<Phase>,
    origin: String,
    own: bool,
}

impl Status {
    pub(crate) fn snapshot(&self) -> serde_json::Value {
        serde_json::json!({
            "url": format!("{}/mcp", self.origin),
            "provider": if self.own { "own_frp" } else { "shared" },
            "phase": *self.rx.borrow(),
        })
    }
}

/// No DNS lookups, credentials or user-selected commands in this decision.
fn plan(
    origin: &str,
    http: SocketAddr,
    port: &str,
    oauth: bool,
    own: bool,
) -> Result<Plan, &'static str> {
    let local_port = port.parse::<u16>().map_err(|_| "invalid local TLS port")?;
    if !oauth || !http.ip().is_loopback() {
        return Err("BezHook requires loopback Herder HTTP with built-in OAuth");
    }
    if local_port == 0 || local_port == http.port() {
        return Err("BezHook requires a separate, nonzero local TLS port");
    }
    let url = crate::oidc::endpoint(origin).map_err(|_| "invalid public origin")?;
    let host = url.host_str().ok_or("missing public DNS name")?;
    if url.scheme() != "https"
        || url.path() != "/"
        || host.parse::<IpAddr>().is_ok()
        || host.len() > 253
        || host.split('.').any(|label| {
            label.is_empty()
                || label.len() > 63
                || label.starts_with('-')
                || label.ends_with('-')
                || !label
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
        })
    {
        return Err("BezHook requires an HTTPS origin with a public DNS name");
    }
    let (sub, domain) = host.split_once('.').ok_or("missing public DNS suffix")?;
    let public_port = url.port().unwrap_or(443);
    if public_port == 0 {
        return Err("invalid public HTTPS port");
    }
    if !own
        && (domain != SHARED_DOMAIN
            || public_port != 443
            || sub.strip_prefix("tls-").is_none_or(str::is_empty))
    {
        return Err("shared BezHook requires https://tls-<label>.t.became.bezrabotnyi.com");
    }
    Ok(Plan {
        sub: sub.into(),
        domain: domain.into(),
        public_port,
        local_port,
        origin: url.origin().ascii_serialization(),
    })
}

fn arguments(plan: &Plan, own_config: Option<&Path>, identity: &Path) -> Vec<OsString> {
    let mut args = vec![
        "tls".into(),
        "--sub".into(),
        plan.sub.clone().into(),
        "--config".into(),
    ];
    match own_config {
        Some(config) => {
            args.extend([
                config.into(),
                "--domain".into(),
                plan.domain.clone().into(),
                "--public-port".into(),
                plan.public_port.to_string().into(),
                "--ttl".into(),
                "0".into(),
            ]);
        }
        None => args.extend(["/dev/null".into(), "--identity-dir".into(), identity.into()]),
    }
    args.push(plan.local_port.to_string().into());
    args
}

#[derive(Deserialize)]
struct Receipt {
    url: String,
    ready: bool,
}

fn confirms(line: &[u8], expected: &str) -> bool {
    line.ends_with(b"\n")
        && serde_json::from_slice::<Receipt>(line)
            .is_ok_and(|receipt| receipt.ready && receipt.url == expected)
}

impl Publisher {
    fn command(&self) -> Command {
        let mut command = Command::new(&self.binary);
        command
            .args(arguments(
                &self.plan,
                self.own_config.as_deref(),
                &self.identity_dir,
            ))
            // Do not leak Herder secrets to the tunnel or allow legacy fleet env to switch modes.
            .env_clear()
            .envs(self.environment.iter().map(|(key, value)| (*key, value)))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            // Provider stderr may contain credentials. The owner can run BezHook separately.
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }
}

pub(crate) fn start(
    origin: &str,
    http: SocketAddr,
    oauth: bool,
    home: &Path,
    closing: watch::Receiver<bool>,
) -> Option<(Status, tokio::task::JoinHandle<()>)> {
    let local = std::env::var_os("AGENT_HERDER_BEZHOOK_TLS_PORT")?;
    let own_config = std::env::var_os("AGENT_HERDER_BEZHOOK_CONFIG").map(PathBuf::from);
    let own = own_config.is_some();
    let (phase, rx) = watch::channel(Phase::Starting);
    let status = Status {
        rx,
        own,
        origin: origin.to_owned(),
    };
    let result = plan(origin, http, local.to_str().unwrap_or(""), oauth, own);
    let task = match result {
        Ok(plan) => {
            let identity_dir = home.join(".agent-herder/bezhook").join(&plan.sub);
            let publisher = Publisher {
                plan,
                binary: std::env::var_os("AGENT_HERDER_BEZHOOK_BIN")
                    .unwrap_or_else(|| "bezhook".into()),
                own_config,
                identity_dir,
                environment: ["HOME", "PATH", "XDG_CONFIG_HOME", "XDG_STATE_HOME"]
                    .into_iter()
                    .filter_map(|name| std::env::var_os(name).map(|value| (name, value)))
                    .collect(),
            };
            tokio::spawn(supervise(publisher, phase, closing))
        }
        Err(reason) => {
            herder::qlog!("[herder-http] BezHook publication not started: {reason}");
            phase.send_replace(Phase::ConfigurationError);
            tokio::spawn(async {})
        }
    };
    Some((status, task))
}

async fn closed(closing: &mut watch::Receiver<bool>) {
    let _ = closing.wait_for(|closed| *closed).await;
}

async fn supervise(
    publisher: Publisher,
    phase: watch::Sender<Phase>,
    mut closing: watch::Receiver<bool>,
) {
    while closing.has_changed().is_ok() && !*closing.borrow() {
        phase.send_replace(Phase::Starting);
        publish(&publisher, &phase, &mut closing).await;
        if *closing.borrow() {
            break;
        }
        phase.send_replace(Phase::Retrying);
        herder::qlog!(
            "[herder-http] BezHook not registered or exited; retrying the same HTTPS address in 30s"
        );
        tokio::select! {
            _ = closed(&mut closing) => break,
            _ = tokio::time::sleep(RETRY_DELAY) => {}
        }
    }
    phase.send_replace(Phase::Stopped);
}

async fn publish(
    publisher: &Publisher,
    phase: &watch::Sender<Phase>,
    closing: &mut watch::Receiver<bool>,
) {
    let Ok(mut child) = publisher.command().spawn() else {
        herder::qlog!("[herder-http] BezHook could not start; check the configured executable");
        return;
    };
    let Some(stdout) = child.stdout.take() else {
        stop(&mut child).await;
        return;
    };
    let mut output = BufReader::new(stdout.take(READY_LIMIT));
    let mut line = Vec::new();
    tokio::select! {
        biased;
        _ = closed(closing) => {},
        result = tokio::time::timeout(READY_TIMEOUT, output.read_until(b'\n', &mut line)) => {
            if matches!(result, Ok(Ok(_))) && confirms(&line, &publisher.plan.origin) {
                phase.send_replace(Phase::Registered);
                tokio::select! {
                    _ = closed(closing) => {},
                    _ = child.wait() => {},
                }
            }
        }
    }
    stop(&mut child).await;
}

async fn stop(child: &mut Child) {
    // Let BezHook release its reservation before falling back to SIGKILL.
    if let Some(pid) = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        if !matches!(
            tokio::time::timeout(STOP_TIMEOUT, child.wait()).await,
            Ok(Ok(_))
        ) {
            let _ = child.kill().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_distinct_tls_port_with_matching_https_oauth_can_publish() {
        for (origin, http, tls, oauth, own, expected) in [
            (
                "https://tls-one.t.became.bezrabotnyi.com",
                "127.0.0.1:8787",
                "8443",
                true,
                false,
                true,
            ),
            (
                "https://one.example.net:9443",
                "127.0.0.1:8787",
                "8443",
                true,
                true,
                true,
            ),
            (
                "https://one.example.net",
                "127.0.0.1:8787",
                "8443",
                true,
                false,
                false,
            ),
            (
                "https://one.t.became.bezrabotnyi.com",
                "127.0.0.1:8787",
                "8443",
                true,
                false,
                false,
            ),
            (
                "https://tls-one.t.became.bezrabotnyi.com:8443",
                "127.0.0.1:8787",
                "8443",
                true,
                false,
                false,
            ),
            (
                "https://one.example.net",
                "0.0.0.0:8787",
                "8443",
                true,
                true,
                false,
            ),
            (
                "https://one.example.net",
                "127.0.0.1:8787",
                "8787",
                true,
                true,
                false,
            ),
            (
                "https://one.example.net",
                "127.0.0.1:8787",
                "0",
                true,
                true,
                false,
            ),
            (
                "https://one.example.net",
                "127.0.0.1:8787",
                "8443",
                false,
                true,
                false,
            ),
            (
                "http://127.0.0.1",
                "127.0.0.1:8787",
                "8443",
                true,
                true,
                false,
            ),
            (
                "https://127.0.0.1",
                "127.0.0.1:8787",
                "8443",
                true,
                true,
                false,
            ),
            (
                "https://one.example.net/tunnel",
                "127.0.0.1:8787",
                "8443",
                true,
                true,
                false,
            ),
        ] {
            assert_eq!(
                plan(origin, http.parse().unwrap(), tls, oauth, own).is_ok(),
                expected,
                "{origin} {http} {tls} {oauth} {own}"
            );
        }
    }

    #[test]
    fn exact_tls_invocations_use_a_persistent_identity_or_an_explicit_config() {
        let http = "127.0.0.1:8787".parse().unwrap();
        let identity = Path::new("/state/bezhook/tls-one");
        let shared = plan(
            "https://tls-one.t.became.bezrabotnyi.com",
            http,
            "8443",
            true,
            false,
        )
        .unwrap();
        let own = plan("https://one.example.net:9443", http, "8443", true, true).unwrap();
        assert_eq!(
            arguments(&shared, None, identity),
            [
                "tls",
                "--sub",
                "tls-one",
                "--config",
                "/dev/null",
                "--identity-dir",
                "/state/bezhook/tls-one",
                "8443"
            ]
            .map(OsString::from),
        );
        assert_eq!(
            arguments(&own, Some(Path::new("/protected/frp.toml")), identity),
            [
                "tls",
                "--sub",
                "one",
                "--config",
                "/protected/frp.toml",
                "--domain",
                "example.net",
                "--public-port",
                "9443",
                "--ttl",
                "0",
                "8443"
            ]
            .map(OsString::from),
        );
    }

    #[test]
    fn readiness_requires_exact_origin_a_complete_json_line_and_explicit_confirmation() {
        let origin = "https://one.example.net";
        for (receipt, expected) in [
            (
                "{\"url\":\"https://one.example.net\",\"ready\":true}\n",
                true,
            ),
            (
                "{\"url\":\"https://one.example.net\",\"ready\":true}",
                false,
            ),
            (
                "{\"url\":\"http://one.example.net\",\"ready\":true}\n",
                false,
            ),
            (
                "{\"url\":\"https://two.example.net\",\"ready\":true}\n",
                false,
            ),
            (
                "{\"url\":\"https://one.example.net\",\"ready\":false}\n",
                false,
            ),
            ("{\"url\":\"https://one.example.net\"}\n", false),
            ("https://one.example.net\n", false),
        ] {
            assert_eq!(
                confirms(receipt.as_bytes(), origin),
                expected,
                "{receipt:?}"
            );
        }
    }

    #[test]
    fn reporting_separates_the_address_from_the_registration_receipt() {
        let (phase, rx) = watch::channel(Phase::Starting);
        let status = Status {
            rx,
            origin: "https://one.example.net".into(),
            own: true,
        };
        assert_eq!(
            status.snapshot(),
            serde_json::json!({
                "url": "https://one.example.net/mcp", "provider": "own_frp", "phase": "starting",
            })
        );
        phase.send_replace(Phase::Registered);
        assert_eq!(status.snapshot()["phase"], "registered");
    }
}
