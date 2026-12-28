//! Every effect of a rollout: commands, files, processes. No decisions here.
use crate::plan::{self, Access};
use serde_json::Value;
use std::fs::{self, File};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

pub type Res<T> = Result<T, String>;

pub const REPO: &str = "megamen32/agent-herder";
pub const UNIT: &str = "agent-herder.service";

/// Where things lie on the machine. One home folder holds them all, so a test brings its own.
pub struct Place {
    pub home: PathBuf,
    pub proc: PathBuf,
    /// The web UI: a folder per version and the link `current`.
    pub ui: PathBuf,
    /// Between two looks at adapters that have not come up yet.
    pub pause: Duration,
}

impl Place {
    pub fn from_env() -> Res<Self> {
        let home = std::env::var_os("HOME").ok_or("HOME is not set")?;
        let proc = std::env::var_os("HERDER_ROLLOUT_PROC").unwrap_or("/proc".into());
        let ui = std::env::var_os("HERDER_ROLLOUT_UI").unwrap_or("/var/www/agent-herder-ui".into());
        let pause = std::env::var("HERDER_ROLLOUT_PAUSE_MS").ok().and_then(|p| p.parse().ok()).unwrap_or(10_000);
        Ok(Self { home: home.into(), proc: proc.into(), ui: ui.into(), pause: Duration::from_millis(pause) })
    }
    pub fn repo(&self) -> PathBuf {
        self.home.join("agents-projects/agent-herder")
    }
    pub fn sources(&self) -> PathBuf {
        self.repo().join(".worktrees/rollout")
    }
    pub fn catalog(&self) -> PathBuf {
        self.home.join("agents-projects/.fleet-candidate")
    }
    pub fn dropin(&self) -> PathBuf {
        self.home.join(format!(".config/systemd/user/{UNIT}.d/zzzz-rust-runtime.conf"))
    }
    pub fn runners(&self, sha: &str) -> PathBuf {
        self.home.join("herder-artifacts/browser-runners").join(sha)
    }
    pub fn work(&self, sha: &str) -> PathBuf {
        self.home.join("herder-artifacts/rollouts").join(sha)
    }
}

pub fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn at<T>(path: &Path, result: std::io::Result<T>) -> Res<T> {
    result.map_err(|e| format!("{}: {e}", path.display()))
}

pub fn read(path: &Path) -> Res<String> {
    at(path, fs::read_to_string(path))
}

pub fn json(path: &Path) -> Res<Value> {
    serde_json::from_str(&read(path)?).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn sha256(path: &Path) -> Res<String> {
    Ok(plan::hex(&at(path, fs::read(path))?))
}

/// Keeps other rollout commands out until it is dropped: they share the folder of the sources.
pub fn alone(place: &Place) -> Res<fs::File> {
    let folder = place.home.join("herder-artifacts/rollouts");
    private_dir(&folder)?;
    let lock = at(&folder, fs::File::create(folder.join("lock")))?;
    lock.try_lock().map(|()| lock).map_err(|_| "another rollout command is at work here".to_owned())
}

/// A folder for this user only.
pub fn private_dir(path: &Path) -> Res<()> {
    at(path, fs::create_dir_all(path))?;
    if mode_of(path) == Some(0o700) {
        return Ok(());
    }
    at(path, fs::set_permissions(path, fs::Permissions::from_mode(0o700)))
}

fn mode_of(path: &Path) -> Option<u32> {
    fs::symlink_metadata(path).ok().map(|m| m.mode() & 0o7777)
}

/// Written beside the target and renamed, so a reader never sees half of it. A file that is right already stays the
/// same file: a release is bound to the inodes and times of what it was built with.
pub fn write(path: &Path, bytes: &[u8], mode: u32) -> Res<()> {
    let plain = fs::symlink_metadata(path).is_ok_and(|m| m.is_file());
    if plain && mode_of(path) == Some(mode) && fs::read(path).is_ok_and(|there| there == bytes) {
        return Ok(());
    }
    let part = path.with_extension(format!("part-{}", std::process::id()));
    let _ = fs::remove_file(&part);
    let mut file = at(&part, File::options().write(true).create_new(true).mode(mode).open(&part))?;
    at(&part, file.write_all(bytes).and_then(|()| file.sync_all()))?;
    at(path, fs::rename(&part, path))
}

pub fn install(from: &Path, to: &Path) -> Res<()> {
    write(to, &at(from, fs::read(from))?, 0o700)
}

pub fn command(program: &str, args: &[String]) -> Command {
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null());
    // A shell opened by another service lacks this, and then systemctl --user finds no bus.
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        if let Ok(me) = fs::metadata("/proc/self") {
            command.env("XDG_RUNTIME_DIR", format!("/run/user/{}", me.uid()));
        }
    }
    command
}

/// Standard output of a command; a failure carries the end of what it said.
pub fn run(program: &str, args: &[&str]) -> Res<String> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    let (ok, out, err) = output(&mut command(program, &args))?;
    if ok {
        return Ok(out);
    }
    Err(format!("{program} {}: {}", args.first().map_or("", |a| a), tail(if err.trim().is_empty() { &out } else { &err })))
}

pub fn output(command: &mut Command) -> Res<(bool, String, String)> {
    let done = command.output().map_err(|e| format!("{:?}: {e}", command.get_program()))?;
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    Ok((done.status.success(), text(&done.stdout), text(&done.stderr)))
}

/// Calls the local Herder MCP endpoint with its existing loopback-only access path.
pub fn mcp_call(port: &str, public_origin: &str, name: &str, arguments: Value) -> Res<Value> {
    const VERSION: &str = "2025-11-25";
    let request = |id, method: &str, params: Value| {
        let mut value = serde_json::json!({"jsonrpc":"2.0", "method":method});
        if !params.is_null() {
            value["params"] = params;
        }
        if let Some(id) = id {
            value["id"] = Value::from(id);
        }
        value
    };
    let post = |body: &Value, initialized: bool| -> Res<Value> {
        let endpoint = format!("http://127.0.0.1:{port}/mcp");
        let host = public_origin.split_once("://").map_or(public_origin, |(_, rest)| rest)
            .split('/').next().unwrap_or_default();
        let mut request = command("curl", &[]);
        request.args([
            "--noproxy", "*", "--fail-with-body", "--connect-timeout", "2", "--max-time", "10",
            "-sS", "-X", "POST",
            &endpoint,
            "-H", "Content-Type: application/json",
            "-H", "Accept: application/json, text/event-stream",
            "-H", &format!("Host: {host}"),
        ]);
        if initialized {
            request.args(["-H", &format!("MCP-Protocol-Version: {VERSION}")]);
        }
        let mut child = request
            .args(["--data-binary", "@-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("local workflow MCP: {error}"))?;
        child.stdin.take().ok_or("local workflow MCP stdin is unavailable")?
            .write_all(body.to_string().as_bytes())
            .map_err(|error| format!("local workflow MCP request: {error}"))?;
        let output = child.wait_with_output().map_err(|error| format!("local workflow MCP: {error}"))?;
        if !output.status.success() {
            return Err(format!("local workflow MCP: {}", String::from_utf8_lossy(&output.stderr).trim()));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let json = text.lines().filter_map(|line| line.strip_prefix("data: ")).last().unwrap_or(&text);
        if json.trim().is_empty() {
            return Ok(Value::Null);
        }
        let response: Value = serde_json::from_str(json).map_err(|error| format!("local workflow MCP response: {error}"))?;
        if body.get("id").is_some() && response.get("result").is_none() && response.get("error").is_none() {
            return Err("local workflow MCP response had no result or error; outcome unknown".into());
        }
        Ok(response)
    };

    let initialized = post(&request(Some(1), "initialize", serde_json::json!({
        "protocolVersion": VERSION,
        "capabilities": {},
        "clientInfo": {"name":"herder-rollout", "version":"1"}
    })), false)?;
    if initialized["error"].is_object() {
        return Err(format!("local workflow MCP initialize failed: {}", initialized["error"]));
    }
    post(&request(None, "notifications/initialized", Value::Null), true)?;
    let response = post(&request(Some(2), "tools/call", serde_json::json!({"name":name, "arguments":arguments})), true)?;
    if response["error"].is_object() {
        return Err(format!("local workflow MCP {name} failed: {}", response["error"]));
    }
    Ok(response["result"].clone())
}

fn tail(text: &str) -> String {
    let lines: Vec<&str> = text.trim().lines().collect();
    lines[lines.len().saturating_sub(4)..].join(" | ")
}

pub fn github(path: &str) -> Res<Value> {
    let out = run("gh", &["api", &format!("repos/{REPO}/{path}")])?;
    serde_json::from_str(&out).map_err(|e| format!("GitHub {path}: {e}"))
}

/// Downloads a build and unpacks it. A torn download is asked for again: the digest tells.
pub fn fetch(artifact: &plan::Artifact, into: &Path) -> Res<()> {
    let zip = into.with_extension("zip");
    let url = format!("repos/{REPO}/actions/artifacts/{}/zip", artifact.id);
    let mut last = String::new();
    for _ in 0..4 {
        let file = at(&zip, File::create(&zip))?;
        let args = ["-n19", "gh", "api", &url].map(str::to_owned);
        let done = command("nice", &args).stdout(file).stderr(Stdio::piped()).output();
        let said = done.map_err(|e| format!("gh: {e}"))?.stderr;
        if sha256(&zip)? == artifact.sha256 {
            private_dir(into)?;
            run("python3", &["-I", "-m", "zipfile", "-e", &text(&zip), &text(into)])?;
            return at(&zip, fs::remove_file(&zip));
        }
        last = tail(&String::from_utf8_lossy(&said));
    }
    Err(format!("download of artifact {} failed four times: {last}", artifact.id))
}

/// Owner and mode of a path and of every folder above it.
pub fn chain(path: &Path) -> Res<Vec<Access>> {
    path.ancestors()
        .map(|p| at(p, fs::symlink_metadata(p)).map(|m| Access { path: text(p), uid: m.uid(), mode: m.mode() }))
        .collect()
}

/// The service's main process and the programs its children run.
pub fn main_pid() -> Res<String> {
    shown("MainPID")
}

/// The name systemd gives to one start of the service; its log lines carry it.
pub fn invocation() -> Res<String> {
    shown("InvocationID")
}

fn shown(property: &str) -> Res<String> {
    Ok(run("systemctl", &["--user", "show", UNIT, "-p", property, "--value"])?.trim().to_owned())
}

pub fn child_programs(place: &Place, pid: &str) -> Vec<String> {
    let tasks = fs::read_dir(place.proc.join(pid).join("task")).into_iter().flatten().flatten();
    tasks
        .filter_map(|t| fs::read_to_string(t.path().join("children")).ok())
        .flat_map(|c| c.split_whitespace().map(str::to_owned).collect::<Vec<_>>())
        .filter_map(|child| fs::read_link(place.proc.join(child).join("exe")).ok())
        .map(|exe| text(&exe))
        .collect()
}
