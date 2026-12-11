//! Per-execution deadline companion, independent of the controller and command
//! worker. It is a transient unit of the existing worker binary, not a daemon.
use super::{
    remote::*,
    remote_endpoint::origin,
    storage::{atomic_json, lock, read_json},
    *,
};
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf, time::Duration};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeadlineState {
    version: u8,
    handle: RemoteHandle,
    scope: LinuxCgroupScope,
    worker: PathBuf,
    worker_sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ready {
    state_digest: String,
    watchdog: ProcessIdentity,
}

pub(crate) fn boot_millis() -> io::Result<u64> {
    #[cfg(target_os = "linux")]
    {
        let mut now: libc::timespec = unsafe { std::mem::zeroed() };
        if unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if now.tv_sec < 0 || now.tv_nsec < 0 {
            return Err(invalid("remote_clock_invalid"));
        }
        Ok(now.tv_sec as u64 * 1000 + now.tv_nsec as u64 / 1_000_000)
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(unsupported("remote_independent_deadline_unavailable"))
    }
}

pub(crate) fn check_capability(config: &RemoteEndpointConfig) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        let runtime = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
        if config.deadline_capability != RemoteDeadlineCapability::LinuxBootWatchdogV1
            || !std::path::Path::new("/usr/bin/systemd-run").is_file()
            || !runtime.join("bus").exists()
            || !fs::metadata(&runtime).is_ok_and(|m| m.uid() == unsafe { libc::geteuid() })
            || !std::path::Path::new("/sys/fs/cgroup/cgroup.controllers").is_file()
        {
            return Err(unsupported("remote_independent_deadline_unavailable"));
        }
        boot_millis()?;
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = config;
        Err(unsupported("remote_independent_deadline_unavailable"))
    }
}

// Each observation stage preserves the original admission I/O order. In
// particular, an untrusted readiness identity never causes a process or lock
// probe, and a delayed watchdog must pass the original permit again.
enum DeadlineAdmissionFacts<'a> {
    Origin(bool),
    Permit {
        permit: &'a StartPermit,
        boot_id: &'a str,
        handle: &'a RemoteHandle,
        scope: Option<&'a ProcessTreeScope>,
    },
    State {
        previous: io::Result<DeadlineState>,
        desired: &'a DeadlineState,
    },
    Ready {
        ready: Option<&'a Ready>,
        digest: &'a str,
        node_ref: &'a str,
        boot_id: &'a str,
    },
    Watchdog(ProcessObservation),
    Lock(bool),
    RecheckPermit {
        permit: &'a StartPermit,
        boot_id: &'a str,
        deadline_boot_ms: u64,
    },
    Waiting(Duration),
}

enum DeadlineAdmissionDecision {
    Admit,
    ValidateRemote,
    PrepareScope(LinuxCgroupScope),
    PersistState,
    RetainState,
    ObserveWatchdog(ProcessIdentity),
    InspectLock,
    RecheckPermit,
    AwaitReadiness,
    Reject(io::Error),
}

fn deadline_admission_decision(
    now_boot_ms: u64,
    facts: DeadlineAdmissionFacts<'_>,
) -> DeadlineAdmissionDecision {
    use DeadlineAdmissionDecision as Decision;
    match facts {
        DeadlineAdmissionFacts::Origin(false) => Decision::Admit,
        DeadlineAdmissionFacts::Origin(true) => Decision::ValidateRemote,
        DeadlineAdmissionFacts::Permit {
            permit,
            boot_id,
            handle,
            scope,
        } => {
            if let Err(error) = permit.validate(boot_id, now_boot_ms, handle.deadline_boot_ms) {
                return Decision::Reject(error);
            }
            if boot_id != handle.boot_id {
                return Decision::Reject(invalid("remote_boot_changed"));
            }
            match scope {
                Some(ProcessTreeScope::LinuxCgroup(scope)) => Decision::PrepareScope(scope.clone()),
                _ => Decision::Reject(unsupported("remote_private_cgroup_unavailable")),
            }
        }
        DeadlineAdmissionFacts::State { previous, desired } => match previous {
            Ok(previous) if previous == *desired => Decision::RetainState,
            Ok(_) => Decision::Reject(invalid("remote_deadline_identity_changed")),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Decision::PersistState,
            Err(error) => Decision::Reject(error),
        },
        DeadlineAdmissionFacts::Ready {
            ready,
            digest,
            node_ref,
            boot_id,
        } => match ready {
            Some(ready)
                if ready.state_digest == digest
                    && ready.watchdog.node_ref == node_ref
                    && ready.watchdog.boot_id == boot_id =>
            {
                Decision::ObserveWatchdog(ready.watchdog.clone())
            }
            _ => Decision::AwaitReadiness,
        },
        DeadlineAdmissionFacts::Watchdog(ProcessObservation::Alive) => Decision::InspectLock,
        DeadlineAdmissionFacts::Watchdog(_) | DeadlineAdmissionFacts::Lock(false) => {
            Decision::AwaitReadiness
        }
        DeadlineAdmissionFacts::Lock(true) => Decision::RecheckPermit,
        DeadlineAdmissionFacts::RecheckPermit {
            permit,
            boot_id,
            deadline_boot_ms,
        } => match permit.validate(boot_id, now_boot_ms, deadline_boot_ms) {
            Ok(()) => Decision::Admit,
            Err(error) => Decision::Reject(error),
        },
        DeadlineAdmissionFacts::Waiting(elapsed) if elapsed >= Duration::from_secs(2) => {
            Decision::Reject(unsupported("remote_deadline_ack_unavailable"))
        }
        DeadlineAdmissionFacts::Waiting(_) => Decision::AwaitReadiness,
    }
}

/// Called after entering the private command unit and before argv spawn. Local
/// executions have no origin and retain their existing launch behavior.
pub(crate) fn admit(store: &ExecutionStore, record: &ExecutionRecord) -> io::Result<()> {
    use DeadlineAdmissionDecision as Decision;
    use DeadlineAdmissionFacts as Facts;

    let origin = origin(store, record)?;
    match deadline_admission_decision(0, Facts::Origin(origin.is_some())) {
        Decision::Admit => return Ok(()),
        Decision::ValidateRemote => (),
        _ => unreachable!("origin decision"),
    }
    let origin = origin.expect("remote origin selected");
    origin.config.validate()?;
    check_capability(&origin.config)?;
    let dir = store.execution_directory(&record.execution_ref)?;
    let permit: StartPermit = read_json(&dir.join("remote-start-permit.json"))?;
    let boot = capture_process(std::process::id(), store.node_ref())?.boot_id;
    let scope = match deadline_admission_decision(
        boot_millis()?,
        Facts::Permit {
            permit: &permit,
            boot_id: &boot,
            handle: &origin.handle,
            scope: record.tree_scope.as_ref(),
        },
    ) {
        Decision::PrepareScope(scope) => scope,
        Decision::Reject(error) => return Err(error),
        _ => unreachable!("permit decision"),
    };
    let desired = DeadlineState {
        version: 1,
        handle: origin.handle,
        scope,
        worker: origin.config.worker,
        worker_sha256: origin.config.worker_sha256,
    };
    // Open a pinned cgroup directory and cgroup.kill before starting any argv.
    // A read-only cgroup or delegated path mismatch is an admission failure.
    #[cfg(target_os = "linux")]
    let _kill = open_kill(&desired)?;
    let state_path = dir.join("remote-deadline.json");
    match deadline_admission_decision(
        0,
        Facts::State {
            previous: read_json(&state_path),
            desired: &desired,
        },
    ) {
        Decision::PersistState => atomic_json(&state_path, &desired)?,
        Decision::RetainState => (),
        Decision::Reject(error) => return Err(error),
        _ => unreachable!("state decision"),
    }
    #[cfg(target_os = "linux")]
    launch_watchdog(store, &desired)?;
    let digest = hash_json(&desired)?;
    let waiting_since = std::time::Instant::now();
    loop {
        let ready = read_json::<Ready>(&dir.join("remote-deadline-ready.json")).ok();
        let decision = deadline_admission_decision(
            0,
            Facts::Ready {
                ready: ready.as_ref(),
                digest: &digest,
                node_ref: store.node_ref(),
                boot_id: &desired.handle.boot_id,
            },
        );
        let decision = match decision {
            Decision::ObserveWatchdog(watchdog) => {
                deadline_admission_decision(0, Facts::Watchdog(observe_process(&watchdog)))
            }
            other => other,
        };
        let decision = match decision {
            Decision::InspectLock => deadline_admission_decision(
                0,
                Facts::Lock(super::storage::lock_is_held(
                    &dir.join("remote-deadline.lock"),
                )?),
            ),
            other => other,
        };
        let decision = match decision {
            // A delayed unit does not renew the authorization or deadline.
            Decision::RecheckPermit => deadline_admission_decision(
                boot_millis()?,
                Facts::RecheckPermit {
                    permit: &permit,
                    boot_id: &boot,
                    deadline_boot_ms: desired.handle.deadline_boot_ms,
                },
            ),
            Decision::AwaitReadiness => {
                deadline_admission_decision(0, Facts::Waiting(waiting_since.elapsed()))
            }
            _ => unreachable!("readiness decision"),
        };
        match decision {
            Decision::Admit => return Ok(()),
            Decision::Reject(error) => return Err(error),
            Decision::AwaitReadiness => std::thread::sleep(Duration::from_millis(20)),
            _ => unreachable!("admission decision"),
        }
    }
}

pub(crate) fn spawn_cutoff(
    store: &ExecutionStore,
    record: &ExecutionRecord,
) -> io::Result<Option<u64>> {
    let Some(origin) = origin(store, record)? else {
        return Ok(None);
    };
    let permit: StartPermit = read_json(
        &store
            .execution_directory(&record.execution_ref)?
            .join("remote-start-permit.json"),
    )?;
    Ok(Some(
        permit.expires_boot_ms.min(origin.handle.deadline_boot_ms),
    ))
}

/// Additional native backstop. The absolute BOOTTIME companion remains the
/// deadline proof, since RuntimeMaxSec starts when systemd activates the unit.
pub(crate) fn runtime_limit(
    store: &ExecutionStore,
    record: &ExecutionRecord,
) -> io::Result<Option<u64>> {
    let Some(origin) = origin(store, record)? else {
        return Ok(None);
    };
    let remaining = origin
        .handle
        .deadline_boot_ms
        .saturating_sub(boot_millis()?);
    if remaining == 0 {
        return Err(invalid("remote_deadline_elapsed_before_unit"));
    }
    Ok(Some(remaining))
}

#[cfg(target_os = "linux")]
fn launch_watchdog(store: &ExecutionStore, state: &DeadlineState) -> io::Result<()> {
    use std::process::{Command, Stdio};
    verify_pinned_file(&state.worker, &state.worker_sha256, false)?;
    let runtime = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
    let log = super::storage::open_private(
        &store
            .execution_directory(&state.handle.execution_ref)?
            .join("deadline-supervisor.log"),
        true,
        true,
    )?;
    let mut child = Command::new("/usr/bin/systemd-run")
        .env_clear()
        .env("XDG_RUNTIME_DIR", &runtime)
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}/bus", runtime.display()),
        )
        .args(["--user", "--quiet", "--collect", "--no-block"])
        .arg(format!(
            "--unit=herder-deadline-{}.service",
            state.handle.execution_ref
        ))
        .args([
            "--property=Type=exec",
            "--property=Restart=on-failure",
            "--property=RestartSec=100ms",
            "--property=StartLimitIntervalSec=0",
            "--property=KillMode=control-group",
        ])
        .arg("--")
        .arg(&state.worker)
        .arg("--deadline-watchdog")
        .arg("--store")
        .arg(store.root())
        .arg("--execution")
        .arg(&state.handle.execution_ref)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .spawn()?;
    let limit = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(result) = child.try_wait()? {
            return if result.success() {
                Ok(())
            } else {
                Err(unsupported("remote_deadline_unit_rejected"))
            };
        }
        if std::time::Instant::now() >= limit {
            let _ = child.kill();
            let _ = child.wait();
            return Err(unsupported("remote_deadline_unit_ack_missing"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(target_os = "linux")]
fn open_kill(state: &DeadlineState) -> io::Result<fs::File> {
    use std::{
        ffi::CString,
        os::{
            fd::{AsRawFd, FromRawFd},
            unix::fs::{MetadataExt, OpenOptionsExt},
        },
    };
    let path = &state.scope.cgroup_path;
    let unit = format!("herder-process-{}.service", state.handle.execution_ref);
    if !path.starts_with("/sys/fs/cgroup")
        || path.file_name().and_then(|v| v.to_str()) != Some(&unit)
        || state.scope.boot_id != state.handle.boot_id
        || capture_process(std::process::id(), &state.handle.executor_node_ref)?.boot_id
            != state.handle.boot_id
    {
        return Err(invalid("remote_cgroup_identity_mismatch"));
    }
    absolute(path)?;
    let directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    let m = directory.metadata()?;
    let root = fs::metadata("/sys/fs/cgroup")?;
    if !m.is_dir()
        || (m.dev(), m.ino()) != (state.scope.device, state.scope.inode)
        || m.dev() != root.dev()
    {
        return Err(invalid("remote_cgroup_identity_mismatch"));
    }
    let name = CString::new("cgroup.kill").expect("literal");
    let fd = unsafe {
        libc::openat(
            directory.as_raw_fd(),
            name.as_ptr(),
            libc::O_WRONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { fs::File::from_raw_fd(fd) })
}

/// Restart=on-failure reruns only this observer, with the same immutable cutoff.
/// It never launches or resumes the command, renews a claim, or sends a message.
pub fn run_deadline_watchdog(store: &ExecutionStore, execution_ref: &str) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        use std::io::Write;
        let dir = store.execution_directory(execution_ref)?;
        let Some(_gate) = lock(&dir.join("remote-deadline.lock"), false)? else {
            return Ok(());
        };
        let state: DeadlineState = read_json(&dir.join("remote-deadline.json"))?;
        let record = store.load_record(execution_ref)?;
        let origin = origin(store, &record)?.ok_or_else(|| invalid("remote_origin_missing"))?;
        if state.version != 1
            || state.handle != origin.handle
            || state.handle.execution_ref != execution_ref
            || state.worker != origin.config.worker
            || state.worker_sha256 != origin.config.worker_sha256
        {
            return Err(invalid("remote_deadline_identity_changed"));
        }
        verify_pinned_file(&state.worker, &state.worker_sha256, false)?;
        if std::env::current_exe()?.canonicalize()? != state.worker {
            return Err(invalid("remote_worker_identity_mismatch"));
        }
        let expected = format!("herder-deadline-{execution_ref}.service");
        let cgroup = fs::read_to_string("/proc/self/cgroup")?;
        if !cgroup
            .lines()
            .filter_map(|v| v.strip_prefix("0::"))
            .any(|v| {
                PathBuf::from(v).file_name().and_then(|n| n.to_str()) == Some(expected.as_str())
            })
        {
            return Err(invalid("remote_deadline_unit_identity_mismatch"));
        }
        let scope = ProcessTreeScope::LinuxCgroup(state.scope.clone());
        if platform::scope_proven_empty(&scope) {
            return Ok(());
        }
        let mut kill = open_kill(&state)?;
        atomic_json(
            &dir.join("remote-deadline-ready.json"),
            &Ready {
                state_digest: hash_json(&state)?,
                watchdog: capture_process(std::process::id(), store.node_ref())?,
            },
        )?;
        loop {
            // Only the immutable, exact whole-tree receipt disarms a live scope.
            // A worker exit, cancellation request, lost lock or controller ACK is
            // insufficient. Empty cgroup/reboot is already kernel terminal proof.
            if let Ok(receipt) = read_json::<CompletionReceipt>(&dir.join("receipt.json"))
                && receipt.execution_ref == execution_ref
                && receipt.node_ref == store.node_ref()
                && receipt.tree_complete
                && !receipt.process_may_be_running
            {
                return Ok(());
            }
            if platform::scope_proven_empty(&scope) {
                return Ok(());
            }
            if boot_millis()? >= state.handle.deadline_boot_ms {
                kill.write_all(b"1\n")?;
                atomic_json(
                    &dir.join("remote-deadline-fired.json"),
                    &serde_json::json!({
                    "version":1,"handle":state.handle,"scope":state.scope,
                    "observed_boot_ms":boot_millis()?,"evidence":"pinned_cgroup_kill"}),
                )?;
                // Do not equate a successful write with stopped descendants.
                // Retain the independent observer until the kernel says empty.
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (store, execution_ref);
        Err(unsupported("remote_independent_deadline_unavailable"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_admission_decision_table() {
        let permit = StartPermit {
            boot_id: "boot".into(),
            observed_boot_ms: 1_000,
            expires_boot_ms: 2_000,
        };
        let other_boot_permit = StartPermit {
            boot_id: "next-boot".into(),
            ..permit.clone()
        };
        let scope = LinuxCgroupScope {
            cgroup_path: "/sys/fs/cgroup/herder-process-example.service".into(),
            device: 1,
            inode: 2,
            boot_id: "boot".into(),
        };
        let tree_scope = ProcessTreeScope::LinuxCgroup(scope.clone());
        let other_scope = ProcessTreeScope::DarwinCoalition(DarwinCoalitionScope {
            coalition_id: 1,
            boot_id: "boot".into(),
            launchd_domain: "example".into(),
            launchd_label: "example".into(),
        });
        let handle = RemoteHandle {
            version: 1,
            controller_node_ref: "controller".into(),
            executor_node_ref: "executor".into(),
            executor_ref: "example".into(),
            execution_ref: "example".into(),
            controller_payload_hash: "a".repeat(64),
            command_hash: "b".repeat(64),
            worker_sha256: "c".repeat(64),
            endpoint_config_sha256: "d".repeat(64),
            nonce: "e".repeat(64),
            root_device: 1,
            root_inode: 2,
            boot_id: "boot".into(),
            deadline_boot_ms: 10_000,
            deadline_unix_ms: 20_000,
        };
        let desired = DeadlineState {
            version: 1,
            handle: handle.clone(),
            scope: scope.clone(),
            worker: "/example/worker".into(),
            worker_sha256: handle.worker_sha256.clone(),
        };
        let mut changed_state = desired.clone();
        changed_state.scope.inode += 1;
        let ready = Ready {
            state_digest: "digest".into(),
            watchdog: ProcessIdentity {
                node_ref: "executor".into(),
                boot_id: "boot".into(),
                pid: 7,
                start_ticks: 11,
            },
        };
        let mut wrong_digest = ready.clone();
        wrong_digest.state_digest = "different".into();
        let mut wrong_node = ready.clone();
        wrong_node.watchdog.node_ref = "other-node".into();
        let mut wrong_boot = ready.clone();
        wrong_boot.watchdog.boot_id = "other-boot".into();

        use DeadlineAdmissionFacts as Facts;
        let permit_facts = |permit, boot_id, scope| Facts::Permit {
            permit,
            boot_id,
            handle: &handle,
            scope,
        };
        let ready_facts = |ready| Facts::Ready {
            ready,
            digest: "digest",
            node_ref: "executor",
            boot_id: "boot",
        };
        let recheck_facts = Facts::RecheckPermit {
            permit: &permit,
            boot_id: "boot",
            deadline_boot_ms: handle.deadline_boot_ms,
        };
        let cases = [
            ("local", 0, Facts::Origin(false), Ok("admit")),
            ("remote", 0, Facts::Origin(true), Ok("validate_remote")),
            (
                "permit before observation",
                999,
                permit_facts(&permit, "boot", Some(&tree_scope)),
                Err((io::ErrorKind::InvalidData, "remote_start_permit_expired")),
            ),
            (
                "permit at observation",
                1_000,
                permit_facts(&permit, "boot", Some(&tree_scope)),
                Ok("prepare_scope"),
            ),
            (
                "permit before expiry",
                1_999,
                permit_facts(&permit, "boot", Some(&tree_scope)),
                Ok("prepare_scope"),
            ),
            (
                "permit at expiry",
                2_000,
                permit_facts(&permit, "boot", Some(&tree_scope)),
                Err((io::ErrorKind::InvalidData, "remote_start_permit_expired")),
            ),
            (
                "permit checked before changed boot",
                1_000,
                permit_facts(&permit, "next-boot", Some(&tree_scope)),
                Err((io::ErrorKind::InvalidData, "remote_start_permit_expired")),
            ),
            (
                "boot changed",
                1_000,
                permit_facts(&other_boot_permit, "next-boot", Some(&tree_scope)),
                Err((io::ErrorKind::InvalidData, "remote_boot_changed")),
            ),
            (
                "missing scope",
                1_000,
                permit_facts(&permit, "boot", None),
                Err((
                    io::ErrorKind::Unsupported,
                    "remote_private_cgroup_unavailable",
                )),
            ),
            (
                "non-linux scope",
                1_000,
                permit_facts(&permit, "boot", Some(&other_scope)),
                Err((
                    io::ErrorKind::Unsupported,
                    "remote_private_cgroup_unavailable",
                )),
            ),
            (
                "missing state",
                0,
                Facts::State {
                    previous: Err(io::Error::from(io::ErrorKind::NotFound)),
                    desired: &desired,
                },
                Ok("persist_state"),
            ),
            (
                "matching state",
                0,
                Facts::State {
                    previous: Ok(desired.clone()),
                    desired: &desired,
                },
                Ok("retain_state"),
            ),
            (
                "different state",
                0,
                Facts::State {
                    previous: Ok(changed_state),
                    desired: &desired,
                },
                Err((
                    io::ErrorKind::InvalidData,
                    "remote_deadline_identity_changed",
                )),
            ),
            (
                "unreadable state",
                0,
                Facts::State {
                    previous: Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "state denied",
                    )),
                    desired: &desired,
                },
                Err((io::ErrorKind::PermissionDenied, "state denied")),
            ),
            (
                "no ready observation",
                0,
                ready_facts(None),
                Ok("await_readiness"),
            ),
            (
                "different ready digest",
                0,
                ready_facts(Some(&wrong_digest)),
                Ok("await_readiness"),
            ),
            (
                "different watchdog node",
                0,
                ready_facts(Some(&wrong_node)),
                Ok("await_readiness"),
            ),
            (
                "different watchdog boot",
                0,
                ready_facts(Some(&wrong_boot)),
                Ok("await_readiness"),
            ),
            (
                "matching ready identity",
                0,
                ready_facts(Some(&ready)),
                Ok("observe_watchdog"),
            ),
            (
                "live watchdog",
                0,
                Facts::Watchdog(ProcessObservation::Alive),
                Ok("inspect_lock"),
            ),
            (
                "gone watchdog",
                0,
                Facts::Watchdog(ProcessObservation::Gone),
                Ok("await_readiness"),
            ),
            (
                "unknown watchdog",
                0,
                Facts::Watchdog(ProcessObservation::Unknown),
                Ok("await_readiness"),
            ),
            (
                "held watchdog lock",
                0,
                Facts::Lock(true),
                Ok("recheck_permit"),
            ),
            (
                "free watchdog lock",
                0,
                Facts::Lock(false),
                Ok("await_readiness"),
            ),
            ("ready with valid permit", 1_999, recheck_facts, Ok("admit")),
            (
                "delayed ready at permit expiry",
                2_000,
                Facts::RecheckPermit {
                    permit: &permit,
                    boot_id: "boot",
                    deadline_boot_ms: handle.deadline_boot_ms,
                },
                Err((io::ErrorKind::InvalidData, "remote_start_permit_expired")),
            ),
            (
                "before acknowledgement deadline",
                0,
                Facts::Waiting(Duration::from_millis(1_999)),
                Ok("await_readiness"),
            ),
            (
                "at acknowledgement deadline",
                0,
                Facts::Waiting(Duration::from_secs(2)),
                Err((
                    io::ErrorKind::Unsupported,
                    "remote_deadline_ack_unavailable",
                )),
            ),
        ];
        for (name, now_boot_ms, facts, expected) in cases {
            let actual = match deadline_admission_decision(now_boot_ms, facts) {
                DeadlineAdmissionDecision::Admit => Ok("admit"),
                DeadlineAdmissionDecision::ValidateRemote => Ok("validate_remote"),
                DeadlineAdmissionDecision::PrepareScope(actual) => {
                    assert_eq!(actual, scope, "{name}");
                    Ok("prepare_scope")
                }
                DeadlineAdmissionDecision::PersistState => Ok("persist_state"),
                DeadlineAdmissionDecision::RetainState => Ok("retain_state"),
                DeadlineAdmissionDecision::ObserveWatchdog(actual) => {
                    assert_eq!(actual, ready.watchdog, "{name}");
                    Ok("observe_watchdog")
                }
                DeadlineAdmissionDecision::InspectLock => Ok("inspect_lock"),
                DeadlineAdmissionDecision::RecheckPermit => Ok("recheck_permit"),
                DeadlineAdmissionDecision::AwaitReadiness => Ok("await_readiness"),
                DeadlineAdmissionDecision::Reject(error) => Err((error.kind(), error.to_string())),
            };
            assert_eq!(
                actual,
                expected.map_err(|(kind, code)| (kind, code.to_owned())),
                "{name}"
            );
        }
    }

    #[test]
    fn local_admission_leaves_remote_deadline_state_absent() {
        let home = tempfile::TempDir::new().unwrap();
        let store = ExecutionStore::open(home.path().join("store"), "local-node").unwrap();
        let record = store
            .prepare_start(StartRequest {
                scratch: None,
                io: None,
                principal_ref: "test-owner".into(),
                session_ref: "test-session".into(),
                request_key: "local-admission".into(),
                argv: vec!["/bin/true".into()],
                cwd: home.path().canonicalize().unwrap(),
                deadline_unix_ms: None,
                stop_grace_ms: 200,
                io: None,
                scratch: None,
            })
            .unwrap();

        admit(&store, &record).unwrap();

        let dir = store.execution_directory(&record.execution_ref).unwrap();
        for name in [
            "remote-start-permit.json",
            "remote-deadline.json",
            "remote-deadline-ready.json",
        ] {
            assert!(!dir.join(name).exists(), "unexpected remote state: {name}");
        }
    }
}
