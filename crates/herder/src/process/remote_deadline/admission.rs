//! Admission of an execution into its remote deadline companion.

use super::*;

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
