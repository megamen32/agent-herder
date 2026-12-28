//! Pure admission decision for a remote deadline (no I/O).

use super::*;

pub(super) fn deadline_admission_decision(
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
