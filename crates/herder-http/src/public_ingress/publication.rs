//! Owns one optional BezHook child. BezHook owns the FRP protocol and name reservation.
mod decision;
use super::Provider;
use decision::{Action, Observation, next};
use serde::Serialize;
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, BufReader},
    process::{Child, ChildStdout, Command},
    sync::watch,
    task::JoinHandle,
    time::{sleep, timeout},
};

const SHARED_DOMAIN: &str = "t.became.bezrabotnyi.com";
const MAX_RECEIPT: u64 = 2048;
const STARTUP: Duration = Duration::from_secs(30);
const RETRY: Duration = Duration::from_secs(15);
const CLOSE: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Status {
    Starting,
    Registered,
    Retrying,
    ConfigError,
    BezhookNotFound,
    BezhookCommandRejected,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    tls_port: u16,
    identity_dir: Option<PathBuf>,
    frp_config: Option<PathBuf>,
}

struct Plan {
    args: Vec<OsString>,
    origin: String,
}

fn plan(
    settings: Settings,
    provider: Provider,
    origin: &str,
    http_ports: [u16; 2],
) -> Result<Plan, &'static str> {
    let Settings {
        tls_port,
        identity_dir,
        frp_config,
    } = settings;
    if tls_port == 0 || http_ports.contains(&tls_port) {
        return Err("BezHook requires a separate nonzero local TLS port, not a Herder HTTP port");
    }
    let url = reqwest::Url::parse(origin).map_err(|_| "invalid BezHook public origin")?;
    if url.scheme() != "https"
        || url.origin().ascii_serialization() != origin
        || url.port() == Some(0)
    {
        return Err("BezHook requires a canonical HTTPS origin");
    }
    let domain = url
        .domain()
        .ok_or("BezHook public origin requires a DNS name")?;
    let (label, suffix) = domain
        .split_once('.')
        .ok_or("BezHook requires a DNS label and suffix")?;
    if domain.len() > 253
        || !domain.split('.').all(|part| {
            let bytes = part.as_bytes();
            (1..=63).contains(&bytes.len())
                && bytes[0] != b'-'
                && bytes[bytes.len() - 1] != b'-'
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        })
    {
        return Err("invalid BezHook DNS name");
    }

    let mut args: Vec<OsString> = ["tls", "--sub", label, "--config"]
        .into_iter()
        .map(Into::into)
        .collect();
    match (provider, identity_dir, frp_config, url.port()) {
        (Provider::Managed, Some(dir), None, None)
            if suffix == SHARED_DOMAIN && label.starts_with("tls-") && dir.is_absolute() =>
        {
            // Do not let a user's ordinary ~/.bezhook.toml switch this to an own fleet.
            args.extend(["/dev/null".into(), "--identity-dir".into(), dir.into_os_string()]);
        }
        (Provider::Frp, None, Some(config), port) if config.is_absolute() => {
            args.extend([
                config.into_os_string(), "--domain".into(), suffix.into(),
                "--public-port".into(), port.unwrap_or(443).to_string().into(),
                "--ttl".into(), "0".into(),
            ]);
            // An explicit --domain also prevents BezHook from using the shared fleet
            // if the own FRP settings file is missing or incomplete.
        }
        (Provider::Managed, ..) => return Err(
            "managed BezHook requires https://tls-LABEL.t.became.bezrabotnyi.com and an absolute identityDir",
        ),
        (Provider::Frp, ..) => return Err("own FRP BezHook requires an absolute frpConfig path"),
        _ => return Err("--mcp-bezhook requires managed or frp MCP ingress"),
    }
    args.push(tls_port.to_string().into());
    Ok(Plan {
        args,
        origin: origin.to_owned(),
    })
}

pub(crate) struct Publisher {
    plan: Plan,
    status: watch::Sender<Status>,
}

impl Publisher {
    pub(super) fn load(
        path: &Path,
        provider: Provider,
        origin: &str,
        http_ports: [u16; 2],
    ) -> Result<(Self, watch::Receiver<Status>), Box<dyn std::error::Error>> {
        if !cfg!(unix) {
            return Err("--mcp-bezhook is supported on Unix only".into());
        }
        let settings = serde_json::from_slice(&std::fs::read(path)?).map_err(|_| {
            "invalid --mcp-bezhook JSON (expected tlsPort and identityDir or frpConfig)"
        })?;
        let plan = plan(settings, provider, origin, http_ports)?;
        let (status, view) = watch::channel(Status::Starting);
        Ok((Self { plan, status }, view))
    }

    pub(crate) fn start(self) -> Running {
        let (stop, signal) = watch::channel(false);
        let task = tokio::spawn(self.supervise(signal));
        Running { stop, task }
    }

    async fn supervise(self, mut stop: watch::Receiver<bool>) {
        let mut action = Action::Launch;
        let mut child = None;
        loop {
            let observation = match action {
                Action::Launch if *stop.borrow() || stop.has_changed().is_err() => {
                    Observation::Stopped
                }
                Action::Launch => {
                    self.status.send_replace(Status::Starting);
                    match self.plan.spawn() {
                        Ok(running) => {
                            child = Some(running);
                            Observation::Spawned
                        }
                        Err(error) => Observation::SpawnFailed(error.kind()),
                    }
                }
                Action::ReadReceipt => {
                    let stdout = child
                        .as_mut()
                        .and_then(|running| running.stdout.take())
                        .expect("BezHook stdout is piped");
                    tokio::select! {
                        biased;
                        _ = stopped(&mut stop) => Observation::Stopped,
                        receipt = read_receipt(stdout) => receipt,
                    }
                }
                Action::AwaitEarlyExit => {
                    // EOF may arrive before the exit status. Reap without sending a
                    // signal so we can classify BezHook's own exit code.
                    let running = child.as_mut().expect("BezHook was spawned");
                    tokio::select! {
                        biased;
                        _ = stopped(&mut stop) => Observation::Stopped,
                        result = timeout(CLOSE, running.wait()) => match result {
                            Ok(Ok(exit)) => Observation::EarlyExit(exit.code()),
                            _ => Observation::EarlyWaitFailed,
                        },
                    }
                }
                Action::AwaitRegisteredExit => {
                    self.status.send_replace(Status::Registered);
                    let running = child.as_mut().expect("BezHook was registered");
                    tokio::select! {
                        biased;
                        _ = stopped(&mut stop) => Observation::Stopped,
                        result = running.wait() => Observation::PublisherExited { reaped: result.is_ok() },
                    }
                }
                Action::Retry {
                    status,
                    reason,
                    close_child,
                } => {
                    if let Some(mut running) = child.take()
                        && close_child
                    {
                        close(&mut running).await;
                    }
                    self.status.send_replace(status);
                    // Never log child output: its config and failures may contain provider credentials.
                    herder::qlog!("herder-http: MCP publication: {reason}; retrying the same name");
                    tokio::select! {
                        biased;
                        _ = stopped(&mut stop) => Observation::Stopped,
                        _ = sleep(RETRY) => Observation::RetryElapsed,
                    }
                }
                Action::Stop => {
                    if let Some(mut running) = child.take() {
                        // Give BezHook a chance to release the name for the next launch.
                        close(&mut running).await;
                    }
                    break;
                }
            };
            action = next(observation, &self.plan.origin);
        }
    }
}

impl Plan {
    fn spawn(&self) -> io::Result<Child> {
        let mut cmd = Command::new("bezhook");
        cmd.env_clear();
        for key in ["PATH", "HOME", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.args(&self.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
    }
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|requested| *requested).await;
}

async fn read_receipt(stdout: ChildStdout) -> Observation {
    let mut input = BufReader::new(stdout.take(MAX_RECEIPT));
    let mut line = Vec::new();
    match timeout(STARTUP, input.read_until(b'\n', &mut line)).await {
        Ok(Ok(0)) => Observation::ReceiptEof,
        Ok(Ok(_)) => Observation::ReceiptLine(line),
        _ => Observation::ReceiptReadFailed,
    }
}

async fn close(child: &mut Child) {
    #[cfg(unix)]
    if matches!(child.try_wait(), Ok(None))
        && let Some(pid) = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(rustix::process::Pid::from_raw)
    {
        let _ = rustix::process::kill_process(pid, rustix::process::Signal::TERM);
        if matches!(timeout(CLOSE, child.wait()).await, Ok(Ok(_))) {
            return;
        }
    }
    // kill_on_drop is the backup if a child cannot be reaped in the budget.
    let _ = timeout(CLOSE, child.kill()).await;
}

pub(crate) struct Running {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Running {
    pub(crate) async fn stop(self) {
        self.stop.send_replace(true);
        let _ = self.task.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANAGED: &str = "https://tls-home.t.became.bezrabotnyi.com";
    const OWN: &str = "https://home.tunnels.example:8444";

    #[test]
    fn managed_plan_keeps_exact_name_and_identity_and_ignores_default_bezhook_config() {
        let settings = || Settings {
            tls_port: 8443,
            identity_dir: Some("/state/herder/identity".into()),
            frp_config: None,
        };
        let build = || plan(settings(), Provider::Managed, MANAGED, [18787, 18788]).unwrap();
        let launch = build();
        let args: Vec<_> = launch
            .args
            .iter()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "tls",
                "--sub",
                "tls-home",
                "--config",
                "/dev/null",
                "--identity-dir",
                "/state/herder/identity",
                "8443",
            ]
        );
        assert_eq!(launch.origin, MANAGED);
        assert_eq!(launch.args, build().args);
        for invalid in [
            "https://home.t.became.bezrabotnyi.com",
            "http://tls-home.t.became.bezrabotnyi.com",
            "https://tls-home.t.became.bezrabotnyi.com/mcp",
            "https://tls-home.t.became.bezrabotnyi.com:8444",
            "https://tls-home.t.became.bezrabotnyi.com.example",
            "https://tls-home.t.example.com",
            "https://tls-a_.t.became.bezrabotnyi.com",
        ] {
            assert!(plan(settings(), Provider::Managed, invalid, [18787, 18788]).is_err());
        }
    }

    #[test]
    fn own_frp_has_explicit_domain_and_never_uses_an_http_port_or_edge_provider() {
        let settings = || Settings {
            tls_port: 8443,
            identity_dir: None,
            frp_config: Some("/secure/frps.toml".into()),
        };
        let launch = plan(settings(), Provider::Frp, OWN, [18787, 18788]).unwrap();
        let args: Vec<_> = launch
            .args
            .iter()
            .map(|arg| arg.to_str().unwrap())
            .collect();
        assert_eq!(
            args,
            [
                "tls",
                "--sub",
                "home",
                "--config",
                "/secure/frps.toml",
                "--domain",
                "tunnels.example",
                "--public-port",
                "8444",
                "--ttl",
                "0",
                "8443",
            ]
        );
        assert_eq!(launch.origin, OWN);
        assert!(plan(settings(), Provider::Frp, OWN, [18787, 8443]).is_err());
        for provider in [
            Provider::Managed,
            Provider::Cloudflare,
            Provider::Ngrok,
            Provider::Existing,
        ] {
            assert!(plan(settings(), provider, OWN, [18787, 18788]).is_err());
        }
    }
}
