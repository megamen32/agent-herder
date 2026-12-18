use super::{ExecutionRecord, ExecutionStore, WORKER_ENVIRONMENT_NAMES, WorkerBackend, invalid};
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) fn executable(
    configured: Option<&Path>,
    backend: WorkerBackend,
    remote: bool,
) -> io::Result<PathBuf> {
    match configured {
        Some(path) => {
            if !path.is_absolute() {
                return Err(invalid(
                    "worker executable must be an absolute configured path",
                ));
            }
            let path = path.canonicalize()?;
            if !path.is_file() {
                return Err(invalid("worker executable is not a file"));
            }
            Ok(path)
        }
        None if cfg!(target_os = "linux") && !remote && backend == WorkerBackend::Direct => {
            // In the forked child this kernel link still denotes the image
            // already running. Do not resolve it through the release catalog:
            // that path can be replaced or removed after service startup.
            Ok(PathBuf::from("/proc/self/exe"))
        }
        None => Err(invalid(
            "service image worker requires direct local Linux execution",
        )),
    }
}

pub(super) fn command(
    store: &ExecutionStore,
    record: &ExecutionRecord,
    dir: &Path,
    worker_binary: &Path,
    user_runtime: &Path,
    use_systemd: bool,
) -> io::Result<Command> {
    let execution_ref = &record.execution_ref;
    let environment_names = WORKER_ENVIRONMENT_NAMES;
    let command = if use_systemd {
        let mut c = Command::new("/usr/bin/systemd-run");
        c.args(["--user", "--quiet", "--collect", "--no-block"])
            .arg(format!("--unit=herder-process-{execution_ref}.service"))
            .args([
                "--property=Type=exec",
                "--property=KillMode=control-group",
                "--property=Restart=no",
            ])
            .arg(format!(
                "--property=StandardOutput=append:{}",
                dir.join("supervisor.log").display()
            ))
            .arg(format!(
                "--property=StandardError=append:{}",
                dir.join("supervisor.log").display()
            ));
        if let Some(remaining) = super::super::remote_deadline::runtime_limit(store, record)? {
            c.arg(format!("--property=RuntimeMaxSec={remaining}ms"))
                .arg("--property=SendSIGKILL=yes")
                .arg("--property=TimeoutStopSec=1s");
        }
        for name in environment_names {
            if let Some(value) = std::env::var_os(name) {
                let mut assignment = std::ffi::OsString::from(format!("--setenv={name}="));
                assignment.push(value);
                c.arg(assignment);
            }
        }
        c.arg("--").arg(worker_binary);
        c.env("XDG_RUNTIME_DIR", user_runtime).env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/bus", user_runtime.display()),
        );
        c
    } else {
        let mut c = Command::new(worker_binary);
        c.env_clear();
        for name in environment_names {
            if let Some(value) = std::env::var_os(name) {
                c.env(name, value);
            }
        }
        c
    };
    Ok(command)
}
