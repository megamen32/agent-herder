use super::*;

/// Facts are sampled only when the preceding decision requests that effect.
/// Keeping the stages explicit preserves terminal-before-cancel and the
/// durable Start marker before the single Start RPC.
pub(super) enum RemoteTickFacts<'a> {
    Poll {
        record: &'a ExecutionRecord,
        handle: Option<&'a RemoteHandle>,
    },
    Observed {
        observed: &'a RemoteObservation,
        handle: Option<&'a RemoteHandle>,
    },
    Cancellation {
        observed: &'a RemoteObservation,
        handle: &'a RemoteHandle,
        requested: bool,
        can_start: bool,
        start_dispatched: bool,
    },
    Authorization {
        handle: &'a RemoteHandle,
        admitted: bool,
    },
    Permit {
        observed: &'a RemoteObservation,
        handle: &'a RemoteHandle,
        valid_for_ms: u64,
    },
    Renewal {
        handle: &'a RemoteHandle,
        admitted: bool,
    },
    Applied {
        observed: &'a RemoteObservation,
        authorization_denied: bool,
    },
    Clock {
        observed: &'a RemoteObservation,
        now_ms: u64,
    },
}

#[derive(Debug)]
pub(super) enum RemoteTickDecision {
    Observe(RemoteAction),
    Finish(CompletionReceipt),
    ReadCancellation,
    Authorize,
    ReadPermitValidity,
    Renew,
    Cancel {
        handle: RemoteHandle,
        persist_request: bool,
        authorization_denied: bool,
    },
    Start {
        handle: RemoteHandle,
        permit: StartPermit,
    },
    ReadClock,
    Persist {
        started_at_unix_ms: Option<u64>,
        state: ExecutionState,
        heartbeat_at_unix_ms: Option<u64>,
        detail: &'static str,
    },
    Refuse(io::Error),
}

pub(super) fn remote_tick_decision(facts: RemoteTickFacts<'_>) -> RemoteTickDecision {
    let unknown = |observed: &RemoteObservation| RemoteTickDecision::Persist {
        started_at_unix_ms: observed.snapshot.record.started_at_unix_ms,
        state: ExecutionState::Unknown,
        heartbeat_at_unix_ms: None,
        detail: "remote execution is not proven live; no command replay and no lease renewal",
    };
    match facts {
        RemoteTickFacts::Poll { record, handle } => {
            let ExecutionRequest::RemoteStart(spec) = &record.request else {
                return RemoteTickDecision::Refuse(invalid("remote_controller_request_mismatch"));
            };
            RemoteTickDecision::Observe(match handle {
                Some(handle) => RemoteAction::Reconcile {
                    handle: handle.clone(),
                },
                None => RemoteAction::Prepare {
                    controller_payload_hash: record.payload_hash.clone(),
                    command: spec.command(),
                },
            })
        }
        RemoteTickFacts::Observed { observed, handle } => {
            if let Some(receipt) = &observed.snapshot.record.receipt {
                RemoteTickDecision::Finish(receipt.clone())
            } else if handle.is_none() {
                RemoteTickDecision::Refuse(invalid("remote_handle_missing"))
            } else {
                RemoteTickDecision::ReadCancellation
            }
        }
        RemoteTickFacts::Cancellation {
            observed,
            handle,
            requested,
            can_start,
            start_dispatched,
        } => {
            if requested || (!can_start && !start_dispatched) {
                RemoteTickDecision::Cancel {
                    handle: handle.clone(),
                    persist_request: false,
                    authorization_denied: false,
                }
            } else if !start_dispatched {
                RemoteTickDecision::Authorize
            } else if observed.snapshot.confirmed_live {
                RemoteTickDecision::Renew
            } else {
                unknown(observed)
            }
        }
        RemoteTickFacts::Authorization { handle, admitted } => {
            if admitted {
                RemoteTickDecision::ReadPermitValidity
            } else {
                RemoteTickDecision::Cancel {
                    handle: handle.clone(),
                    persist_request: true,
                    authorization_denied: true,
                }
            }
        }
        RemoteTickFacts::Permit {
            observed,
            handle,
            valid_for_ms,
        } => {
            let valid_for = valid_for_ms.min(MAX_PERMIT_MS);
            if valid_for == 0 {
                return RemoteTickDecision::Refuse(invalid("remote_start_authorization_expired"));
            }
            let permit = StartPermit {
                boot_id: observed.observed_boot_id.clone(),
                observed_boot_ms: observed.observed_boot_ms,
                expires_boot_ms: observed
                    .observed_boot_ms
                    .saturating_add(valid_for)
                    .min(handle.deadline_boot_ms),
            };
            match permit.validate(
                &handle.boot_id,
                observed.observed_boot_ms,
                handle.deadline_boot_ms,
            ) {
                Ok(()) => RemoteTickDecision::Start {
                    handle: handle.clone(),
                    permit,
                },
                Err(error) => RemoteTickDecision::Refuse(error),
            }
        }
        RemoteTickFacts::Renewal { handle, admitted } => {
            if admitted {
                RemoteTickDecision::ReadClock
            } else {
                RemoteTickDecision::Cancel {
                    handle: handle.clone(),
                    persist_request: true,
                    authorization_denied: false,
                }
            }
        }
        RemoteTickFacts::Applied {
            observed,
            authorization_denied,
        } => {
            if let Some(receipt) = &observed.snapshot.record.receipt {
                RemoteTickDecision::Finish(receipt.clone())
            } else if authorization_denied {
                RemoteTickDecision::Refuse(invalid("remote_start_authorization_unavailable"))
            } else if observed.snapshot.confirmed_live {
                RemoteTickDecision::ReadClock
            } else {
                unknown(observed)
            }
        }
        RemoteTickFacts::Clock { observed, now_ms } => {
            if observed.snapshot.confirmed_live {
                RemoteTickDecision::Persist {
                    started_at_unix_ms: observed.snapshot.record.started_at_unix_ms,
                    state: ExecutionState::Running,
                    heartbeat_at_unix_ms: Some(now_ms),
                    detail: "verified remote execution is live; controller and executor identities remain distinct",
                }
            } else {
                unknown(observed)
            }
        }
    }
}
