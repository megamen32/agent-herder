use super::*;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DisabledGuardDecision {
    Reject,
    Check,
    Finish,
}

pub(super) fn disabled_guard(request: &BridgeRequest) -> DisabledGuardDecision {
    if request.project.is_some()
        || request.owner.is_some()
        || request.token.is_some()
        || request.fence.is_some()
        || request.deployment_target.is_some()
        || request.ttl_seconds.is_some()
        || request.cleanup
    {
        return DisabledGuardDecision::Reject;
    }
    match request.action {
        BridgeAction::Check => DisabledGuardDecision::Check,
        BridgeAction::Finished => DisabledGuardDecision::Finish,
        _ => DisabledGuardDecision::Reject,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum DisabledOccupancyDecision {
    Acquire,
    Refuse,
    Guard,
    Bypass,
    Invalid,
}

pub(super) fn disabled_occupancy(
    action: BridgeAction,
    explicit_only: bool,
) -> DisabledOccupancyDecision {
    match action {
        BridgeAction::Acquire => DisabledOccupancyDecision::Acquire,
        _ if explicit_only => DisabledOccupancyDecision::Refuse,
        BridgeAction::Guard => DisabledOccupancyDecision::Guard,
        BridgeAction::Check | BridgeAction::Renew | BridgeAction::Release => {
            DisabledOccupancyDecision::Bypass
        }
        BridgeAction::Status | BridgeAction::Finished => DisabledOccupancyDecision::Invalid,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum QueueCallbackDecision {
    Wait,
    Retry,
    Granted,
}

/// A queued disposition is persisted without trying canonical acquisition.
/// Every other disposition tries it; only an explicit acquired=true grants
/// and copies the queue metadata. All other results ask the queue to retry.
pub(super) fn queue_callback(waiting: bool, acquired: bool) -> QueueCallbackDecision {
    if waiting {
        QueueCallbackDecision::Wait
    } else if acquired {
        QueueCallbackDecision::Granted
    } else {
        QueueCallbackDecision::Retry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(action: BridgeAction) -> BridgeRequest {
        BridgeRequest {
            action,
            project: None,
            owner: None,
            ttl_seconds: None,
            token: None,
            fence: None,
            deployment_target: None,
            cleanup: false,
        }
    }

    #[test]
    fn disabled_guard_table() {
        for (action, expected) in [
            (BridgeAction::Check, DisabledGuardDecision::Check),
            (BridgeAction::Finished, DisabledGuardDecision::Finish),
            (BridgeAction::Acquire, DisabledGuardDecision::Reject),
            (BridgeAction::Status, DisabledGuardDecision::Reject),
            (BridgeAction::Renew, DisabledGuardDecision::Reject),
            (BridgeAction::Release, DisabledGuardDecision::Reject),
            (BridgeAction::Guard, DisabledGuardDecision::Reject),
        ] {
            assert_eq!(disabled_guard(&request(action)), expected);
        }

        let fields: [fn(&mut BridgeRequest); 7] = [
            |r| r.project = Some(PathBuf::from("/project")),
            |r| {
                r.owner = Some(ReleaseOwner {
                    host_id: "host".into(),
                    harness: "test".into(),
                    native_session_id: "session".into(),
                    process: None,
                })
            },
            |r| r.token = Some("token".into()),
            |r| r.fence = Some(1),
            |r| {
                r.deployment_target = Some(DeploymentTarget {
                    fleet_dir: PathBuf::from("/fleet"),
                    unit: "unit".into(),
                })
            },
            |r| r.ttl_seconds = Some(1),
            |r| r.cleanup = true,
        ];
        for set_field in fields {
            for action in [BridgeAction::Check, BridgeAction::Finished] {
                let mut r = request(action);
                set_field(&mut r);
                assert_eq!(disabled_guard(&r), DisabledGuardDecision::Reject);
            }
        }
    }

    #[test]
    fn disabled_occupancy_table() {
        use DisabledOccupancyDecision::*;
        for (action, explicit_only, expected) in [
            (BridgeAction::Acquire, false, Acquire),
            (BridgeAction::Acquire, true, Acquire),
            (BridgeAction::Guard, false, Guard),
            (BridgeAction::Guard, true, Refuse),
            (BridgeAction::Check, false, Bypass),
            (BridgeAction::Renew, false, Bypass),
            (BridgeAction::Release, false, Bypass),
            (BridgeAction::Check, true, Refuse),
            (BridgeAction::Renew, true, Refuse),
            (BridgeAction::Release, true, Refuse),
            (BridgeAction::Status, false, Invalid),
            (BridgeAction::Status, true, Refuse),
            (BridgeAction::Finished, false, Invalid),
            (BridgeAction::Finished, true, Refuse),
        ] {
            assert_eq!(disabled_occupancy(action, explicit_only), expected);
        }
    }

    #[test]
    fn queue_callback_table() {
        use QueueCallbackDecision::*;
        for (waiting, acquired, expected) in [
            (true, false, Wait),
            (true, true, Wait),
            (false, false, Retry),
            (false, true, Granted),
        ] {
            assert_eq!(queue_callback(waiting, acquired), expected);
        }
    }
}
