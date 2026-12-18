use crate::process::{remote::*, *};
use serde::{Deserialize, Serialize};
use std::{io, path::Path};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemoteOrigin {
    pub handle: RemoteHandle,
    pub config: RemoteEndpointConfig,
}

#[derive(Debug, Clone)]
pub(super) struct EndpointBoot {
    pub(super) id: String,
    pub(super) milliseconds: u64,
}

pub(super) enum EndpointObservation<'a> {
    Route,
    PrepareRequest,
    PrepareCwd(&'a Path),
    PrepareRecord {
        exists: bool,
    },
    PrepareOrigin {
        saved: Option<&'a RemoteOrigin>,
        state: &'a ExecutionState,
        launch_marker: Option<bool>,
    },
    PrepareSeed {
        execution_ref: &'a str,
        command_hash: &'a str,
        remaining_ms: u64,
        nonce: &'a str,
        boot: &'a EndpointBoot,
    },
    StartPermit {
        saved: &'a io::Result<StartPermit>,
        boot: Option<&'a EndpointBoot>,
    },
    Snapshot,
    ReconcilePermit {
        saved: &'a io::Result<StartPermit>,
        boot: Option<&'a EndpointBoot>,
    },
    Cancellation {
        not_proven: bool,
    },
}

pub(super) struct EndpointFacts<'a> {
    pub(super) config: &'a RemoteEndpointConfig,
    pub(super) config_hash: &'a str,
    pub(super) observed: EndpointObservation<'a>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum EndpointDecision {
    CheckCapability,
    OpenStore,
    PrepareIdentity { execution_ref: String },
    ReadPrepareRecord,
    ObserveWallClock,
    PrepareLocal,
    ObserveLaunchMarker,
    ObserveOriginSeed { remaining_ms: u64 },
    PersistOrigin(RemoteHandle),
    Reuse(RemoteHandle),
    ObserveBoot,
    PropagatePermitReadError,
    PersistPermitAndLaunch,
    ReadStatus,
    ObserveReconcilePermit,
    ReadReconcile,
    CancelUnlaunchedAndReconcile,
    CancelAndStatus,
}
