//! Deadline record shapes and admission observations.

use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeadlineState {
    pub(super) version: u8,
    pub(super) handle: RemoteHandle,
    pub(super) scope: LinuxCgroupScope,
    pub(super) worker: PathBuf,
    pub(super) worker_sha256: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ready {
    pub(super) state_digest: String,
    pub(super) watchdog: ProcessIdentity,
}

// Each observation stage preserves the original admission I/O order. In
// particular, an untrusted readiness identity never causes a process or lock
// probe, and a delayed watchdog must pass the original permit again.
pub(super) enum DeadlineAdmissionFacts<'a> {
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

pub(super) enum DeadlineAdmissionDecision {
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
