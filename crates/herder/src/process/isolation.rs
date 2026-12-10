//! The filesystem/namespace shell shared by native processes and Codex repair.
//! The long-lived process supervisor stays outside this disposable sandbox.
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    ffi::CString,
    fs::{self, File, OpenOptions},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIsolation {
    pub bubblewrap: PathBuf,
    pub read_only: Vec<PathBuf>,
    pub read_write: Vec<PathBuf>,
    pub deny_network: bool,
}

fn denied(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

pub fn trusted_executable(path: &Path) -> io::Result<()> {
    if !path.is_absolute() || path.canonicalize()? != path {
        return Err(denied(
            "sandbox executable must be an absolute canonical path",
        ));
    }
    let m = fs::symlink_metadata(path)?;
    if !m.is_file() || m.mode() & 0o6022 != 0 || m.mode() & 0o111 == 0 {
        return Err(denied(
            "sandbox executable is not a trusted unprivileged program",
        ));
    }
    let uid = unsafe { libc::geteuid() };
    for (index, ancestor) in path.ancestors().enumerate() {
        let metadata = fs::symlink_metadata(ancestor)?;
        if (metadata.uid() != 0 && metadata.uid() != uid)
            || metadata.mode() & 0o022 != 0
            || (index > 0 && !metadata.is_dir())
        {
            return Err(denied(
                "sandbox executable or ancestor is not owned and protected",
            ));
        }
    }
    Ok(())
}

/// Existing repair worker namespace construction, with explicit network policy.
/// This function does not add a workspace, an AI process, or credentials.
pub fn base_command(bubblewrap: &Path, deny_network: bool) -> Command {
    let mut command = Command::new(bubblewrap);
    command.env_clear().args([
        "--die-with-parent",
        "--unshare-pid",
        "--unshare-ipc",
        "--unshare-uts",
        "--new-session",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
        "--dir",
        "/etc",
    ]);
    if deny_network {
        command.arg("--unshare-net");
    }
    command
}

fn add_system_mounts(command: &mut Command) {
    for path in ["/usr", "/bin", "/lib", "/lib64"] {
        if Path::new(path).exists() {
            command.args(["--ro-bind", path, path]);
        }
    }
}

/// Probe the required namespaces before registering an execution. No fallback.
pub fn available(isolation: &ProcessIsolation) -> io::Result<()> {
    if !cfg!(target_os = "linux") {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "bubblewrap requires Linux",
        ));
    }
    trusted_executable(&isolation.bubblewrap)?;
    let mut command = base_command(&isolation.bubblewrap, isolation.deny_network);
    add_system_mounts(&mut command);
    // bubblewrap's json-status protocol emits exit-code only after its exec
    // barrier succeeds. Exercise that capability, not a version string or the
    // launcher's exit status alone. Real commands use the worker helper below
    // because this protocol flattens signals into 128+n.
    let (mut acknowledgement, writer) = super::native_spawn::Observation::pair()?;
    command
        .arg("--json-status-fd")
        .arg(writer.as_raw_fd().to_string())
        .args(["--clearenv", "--", "/usr/bin/true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    super::native_spawn::inherit_status(&mut command, writer);
    let mut child = command.spawn()?;
    drop(command);
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        if let Err(error) = acknowledgement.poll() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                acknowledgement.finish_probe()
            } else {
                Err(denied("required sandbox namespaces unavailable"))
            };
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "sandbox capability probe timed out",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn open_mount_nofollow(path: &Path) -> io::Result<File> {
    // Pin each directory relative to the preceding descriptor. A canonicalize
    // check followed by open(path, O_NOFOLLOW) only protects the final component;
    // an ancestor symlink swapped in between can otherwise expose private state.
    #[cfg(target_os = "linux")]
    let flags = libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    if !path.is_absolute() {
        return Err(denied("sandbox mount must be absolute"));
    }
    let mut pinned = OpenOptions::new()
        .read(true)
        .custom_flags(flags | libc::O_DIRECTORY)
        .open("/")?;
    let mut components = path.components().peekable();
    while let Some(component) = components.next() {
        let name = match component {
            Component::RootDir => continue,
            Component::Normal(name) => name,
            _ => return Err(denied("invalid sandbox mount component")),
        };
        let name =
            CString::new(name.as_bytes()).map_err(|_| denied("invalid sandbox mount component"))?;
        let directory = if components.peek().is_some() {
            libc::O_DIRECTORY
        } else {
            0
        };
        let fd = unsafe { libc::openat(pinned.as_raw_fd(), name.as_ptr(), flags | directory) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // Ownership transfers exactly once. O_PATH can open a final symlink
        // itself, so reject that inode explicitly before using it as a mount.
        let next = unsafe { File::from_raw_fd(fd) };
        let metadata = next.metadata()?;
        if metadata.file_type().is_symlink() || (!metadata.is_dir() && !metadata.is_file()) {
            return Err(denied(
                "sandbox mount component is not a regular file or directory",
            ));
        }
        pinned = next;
    }
    Ok(pinned)
}

fn pin_mount(path: &Path) -> io::Result<File> {
    if !path.is_absolute()
        || path.components().any(|c| matches!(c, Component::ParentDir))
        || path == Path::new("/")
        || path.canonicalize()? != path
    {
        return Err(denied("sandbox mount must be an exact canonical path"));
    }
    let file = open_mount_nofollow(path)?;
    let actual = fs::symlink_metadata(path)?;
    let pinned = file.metadata()?;
    if actual.file_type().is_symlink()
        || (actual.dev(), actual.ino()) != (pinned.dev(), pinned.ino())
        || (!pinned.is_dir() && !pinned.is_file())
    {
        return Err(denied("sandbox mount identity changed"));
    }
    Ok(file)
}

/// Build a literal argv command. Guest environment applies only inside bwrap;
/// it can never preload code into the launcher before isolation is established.
pub fn command(
    argv: &[String],
    cwd: &Path,
    isolation: &ProcessIsolation,
    env: &BTreeMap<String, String>,
) -> io::Result<Command> {
    command_inner(argv, cwd, isolation, env, None)
}

/// Observe the real program through the same worker's short internal helper.
/// No profile, process store, or wider runtime directory enters the sandbox.
pub(crate) fn command_observed(
    argv: &[String],
    cwd: &Path,
    isolation: &ProcessIsolation,
    env: &BTreeMap<String, String>,
) -> io::Result<(Command, super::native_spawn::Observation)> {
    let helper = std::env::current_exe()?.canonicalize()?;
    trusted_executable(&helper)?;
    let (observation, writer) = super::native_spawn::Observation::pair()?;
    let mut command = command_inner(
        argv,
        cwd,
        isolation,
        env,
        Some((&helper, writer.as_raw_fd())),
    )?;
    super::native_spawn::inherit_status(&mut command, writer);
    Ok((command, observation))
}

fn command_inner(
    argv: &[String],
    cwd: &Path,
    isolation: &ProcessIsolation,
    env: &BTreeMap<String, String>,
    helper: Option<(&Path, RawFd)>,
) -> io::Result<Command> {
    trusted_executable(&isolation.bubblewrap)?;
    if argv.is_empty()
        || !cwd.is_absolute()
        || cwd.canonicalize()? != cwd
        || !isolation
            .read_write
            .iter()
            .any(|root| cwd.starts_with(root))
    {
        return Err(denied("invalid isolated command or working directory"));
    }
    let mut command = base_command(&isolation.bubblewrap, isolation.deny_network);
    add_system_mounts(&mut command);
    let mut pins = Vec::new();
    for (paths, flag) in [
        (&isolation.read_only, "--ro-bind-fd"),
        (&isolation.read_write, "--bind-fd"),
    ] {
        for path in paths {
            let file = pin_mount(path)?;
            command
                .arg(flag)
                .arg(file.as_raw_fd().to_string())
                .arg(path);
            pins.push(file);
        }
    }
    command.arg("--chdir").arg(cwd).arg("--clearenv");
    for (name, value) in env {
        command.arg("--setenv").arg(name).arg(value);
    }
    if let Some((helper, status_fd)) = helper {
        let file = pin_mount(helper)?;
        command
            // The trusted nondumpable helper is namespace PID1. There must
            // not be an intermediate dumpable init retaining a transient copy
            // of the private receipt socket while the guest starts.
            .arg("--as-pid-1")
            .arg("--ro-bind-fd")
            .arg(file.as_raw_fd().to_string())
            .arg("/herder-process-launch");
        pins.push(file);
        command
            .args(["--", "/herder-process-launch", "--isolated-child"])
            .arg(status_fd.to_string())
            .arg("--")
            .args(argv);
    } else {
        command.arg("--").args(argv);
    }
    // The fd list is prepared before fork; the pre-exec hook only performs
    // async-signal-safe syscalls. bwrap consumes/ closes the inherited mount fds.
    let fds: Vec<RawFd> = pins.iter().map(AsRawFd::as_raw_fd).collect();
    unsafe {
        command.pre_exec(move || {
            let _keep_alive = &pins;
            for fd in &fds {
                if libc::fcntl(*fd, libc::F_SETFD, 0) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    Ok(command)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn native_isolation_mount_open_rejects_an_ancestor_swapped_after_validation() {
        let temp = tempfile::tempdir().unwrap();
        let parent = temp.path().join("approved-parent");
        let mount = parent.join("work");
        let foreign = temp.path().join("foreign-owner");
        fs::create_dir_all(&mount).unwrap();
        fs::create_dir_all(foreign.join("work")).unwrap();
        assert_eq!(mount.canonicalize().unwrap(), mount);
        // Model the exact validation/open boundary, rather than relying on a
        // scheduler to win a symlink race during a probabilistic stress test.
        fs::rename(&parent, temp.path().join("original-parent")).unwrap();
        std::os::unix::fs::symlink(&foreign, &parent).unwrap();
        assert!(
            open_mount_nofollow(&mount).is_err(),
            "mount pinning must not follow a replaced ancestor into private state"
        );
    }
}
