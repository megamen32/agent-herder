use serde::{Serialize, de::DeserializeOwned};
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

pub type Result<T> = std::result::Result<T, &'static str>;

pub fn private_dir(path: &Path) -> Result<PathBuf> {
    match fs::DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
        Err(_) => return Err("cannot create state directory"),
    }
    let m = fs::symlink_metadata(path).map_err(|_| "cannot inspect state directory")?;
    if !m.is_dir() || m.permissions().mode() & 0o077 != 0 {
        return Err("state directory must be a real directory with mode 0700");
    }
    path.canonicalize()
        .map_err(|_| "cannot resolve state directory")
}

pub fn read<T: DeserializeOwned>(path: &Path) -> Result<T> {
    serde_json::from_slice(&fs::read(path).map_err(|_| "state missing or unreadable")?)
        .map_err(|_| "invalid state receipt")
}

pub fn optional<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|_| "invalid state receipt"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err("state is unreadable"),
    }
}

pub fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|_| "cannot encode state")?;
    let tmp = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|_| "cannot open private receipt")?;
    file.write_all(&bytes)
        .and_then(|()| file.sync_all())
        .map_err(|_| "cannot save receipt")?;
    fs::rename(&tmp, path).map_err(|_| "cannot commit receipt")?;
    if let Some(parent) = path.parent() {
        File::open(parent)
            .and_then(|f| f.sync_all())
            .map_err(|_| "cannot sync receipt directory")?;
    }
    Ok(())
}

pub fn lock(path: &Path) -> Result<File> {
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(|_| "cannot open rollout lock")?;
    lock.try_lock().map_err(|_| "another rollout is active")?;
    Ok(lock)
}

// GNU timeout places the command and ordinary descendants in a process group.
// Child output is never forwarded, including on failed inspection or checks.
pub fn bounded(cmd: &Command, ttl: Duration, capture: bool) -> Result<Output> {
    if ttl.is_zero() {
        return Err("command deadline elapsed");
    }
    let mut wrapper = Command::new("timeout");
    wrapper
        .args(["--kill-after=1s", &format!("{}s", ttl.as_secs_f64())])
        .arg(cmd.get_program())
        .args(cmd.get_args())
        .stdin(Stdio::null())
        .stderr(Stdio::null());
    if !capture {
        wrapper.stdout(Stdio::null());
    }
    if let Some(cwd) = cmd.get_current_dir() {
        wrapper.current_dir(cwd);
    }
    wrapper.output().map_err(|_| "cannot run bounded command")
}

pub fn text(cmd: &Command, ttl: Duration) -> Result<String> {
    let out = bounded(cmd, ttl, true)?;
    if !out.status.success() {
        return Err("inspection command failed");
    }
    String::from_utf8(out.stdout).map_err(|_| "invalid inspection reply")
}

pub fn effect(cmd: &Command, ttl: Duration) -> Result<()> {
    if bounded(cmd, ttl, false)?.status.success() {
        Ok(())
    } else {
        Err("switch command failed or timed out")
    }
}
