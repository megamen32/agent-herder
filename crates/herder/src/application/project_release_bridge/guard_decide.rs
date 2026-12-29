use super::*;

pub(super) fn validate_request(request: &BridgeRequest) -> Result<()> {
    if request.project.is_some()
        || request.owner.is_some()
        || request.token.is_some()
        || request.fence.is_some()
        || request.deployment_target.is_some()
        || request.ttl_seconds.is_some()
        || !matches!(request.action, BridgeAction::Check | BridgeAction::Finished)
        || (request.action == BridgeAction::Finished && request.cleanup)
    {
        Err(invalid())
    } else {
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ClaimRead {
    ById,
    VerifyLive,
}

pub(super) fn claim_read(request: &BridgeRequest) -> ClaimRead {
    if request.cleanup || request.action == BridgeAction::Finished {
        ClaimRead::ById
    } else {
        ClaimRead::VerifyLive
    }
}

pub(super) fn validate_purpose(
    purpose: &CompatPurpose,
    admitted: &CompatPurpose,
    mapping: &ProjectMapping,
) -> Result<()> {
    if purpose.owner != admitted.owner
        || purpose.fence != admitted.fence
        || purpose.revision != mapping.revision
        || purpose.deployment_target != mapping.deployment_target
    {
        Err(proof_error())
    } else {
        Ok(())
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReceiptDecision {
    Replay(GuardEvidence),
    Create,
}

pub(super) fn receipt_decision(
    evidence: &GuardEvidence,
    saved: Option<GuardEvidence>,
) -> Result<ReceiptDecision> {
    match saved {
        Some(v) => {
            let mut expected = evidence.clone();
            expected.finished_at_seconds = v.finished_at_seconds;
            if v != expected || v.finished_at_seconds.is_none() {
                Err(proof_error())
            } else {
                Ok(ReceiptDecision::Replay(v))
            }
        }
        None => Ok(ReceiptDecision::Create),
    }
}

pub(super) fn new_receipt(evidence: &GuardEvidence, now: u64) -> GuardEvidence {
    let mut v = evidence.clone();
    v.finished_at_seconds = Some(now);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(action: BridgeAction, cleanup: bool) -> BridgeRequest {
        BridgeRequest {
            action,
            cleanup,
            project: None,
            owner: None,
            token: None,
            fence: None,
            deployment_target: None,
            ttl_seconds: None,
        }
    }

    fn owner() -> ReleaseOwner {
        ReleaseOwner {
            host_id: "host".into(),
            harness: "test".into(),
            native_session_id: "session".into(),
            process: None,
        }
    }

    fn target() -> DeploymentTarget {
        DeploymentTarget {
            fleet_dir: PathBuf::from("/fleet"),
            unit: "unit".into(),
        }
    }

    #[test]
    fn request_form_table() {
        use BridgeAction::*;
        for (action, cleanup, accepted) in [
            (Check, false, true),
            (Check, true, true),
            (Finished, false, true),
            (Finished, true, false),
            (Acquire, false, false),
            (Status, false, false),
            (Renew, false, false),
            (Release, false, false),
            (Guard, false, false),
        ] {
            assert_eq!(
                validate_request(&request(action, cleanup)),
                if accepted { Ok(()) } else { Err(invalid()) }
            );
        }
        let fields: [fn(&mut BridgeRequest); 6] = [
            |r| r.project = Some(PathBuf::from("/project")),
            |r| r.owner = Some(owner()),
            |r| r.token = Some(String::new()),
            |r| r.fence = Some(0),
            |r| r.deployment_target = Some(target()),
            |r| r.ttl_seconds = Some(0),
        ];
        for action in [Check, Finished] {
            for set_field in fields {
                let mut r = request(action, false);
                set_field(&mut r);
                assert_eq!(validate_request(&r), Err(invalid()));
            }
        }
    }

    #[test]
    fn claim_read_table() {
        for (action, cleanup, expected) in [
            (BridgeAction::Check, false, ClaimRead::VerifyLive),
            (BridgeAction::Check, true, ClaimRead::ById),
            (BridgeAction::Finished, false, ClaimRead::ById),
            (BridgeAction::Finished, true, ClaimRead::ById),
        ] {
            assert_eq!(claim_read(&request(action, cleanup)), expected);
        }
    }

    #[test]
    fn purpose_table() {
        let admitted = CompatPurpose {
            schema: "schema".into(),
            seal_id: "seal".into(),
            project: PathBuf::from("/project"),
            owner: owner(),
            fence: 7,
            revision: 2,
            ttl_seconds: 10,
            deployment_target: None,
        };
        let mapping = ProjectMapping {
            project: admitted.project.clone(),
            resource_ref: ResourceRef("project:test".into()),
            revision: 3,
            previous_fence: 0,
            deployment_target: Some(target()),
            default_for_project: None,
        };
        let mut matching = admitted.clone();
        matching.revision = mapping.revision;
        matching.deployment_target = mapping.deployment_target.clone();
        let cases: [(fn(&mut CompatPurpose), Result<()>); 6] = [
            (|_| {}, Ok(())),
            (|p| p.owner.host_id = "other".into(), Err(proof_error())),
            (|p| p.fence += 1, Err(proof_error())),
            (|p| p.revision -= 1, Err(proof_error())),
            (|p| p.deployment_target = None, Err(proof_error())),
            (|p| p.ttl_seconds += 1, Ok(())),
        ];
        for (change, expected) in cases {
            let mut purpose = matching.clone();
            change(&mut purpose);
            assert_eq!(validate_purpose(&purpose, &admitted, &mapping), expected);
        }
    }

    fn evidence() -> GuardEvidence {
        GuardEvidence {
            version: 1,
            guard_id: "guard".into(),
            execution_ref: "execution".into(),
            resource_ref: ResourceRef("project:test".into()),
            claim_id: "claim".into(),
            principal_ref: "principal".into(),
            revision: 3,
            fence: 7,
            started_at_seconds: 10,
            finished_at_seconds: None,
        }
    }

    #[test]
    fn receipt_decision_table() {
        let intent = evidence();
        let mut finished = intent.clone();
        finished.finished_at_seconds = Some(20);
        assert_eq!(receipt_decision(&intent, None), Ok(ReceiptDecision::Create));
        let cases: [(fn(&mut GuardEvidence), bool); 12] = [
            (|_| {}, true),
            (|v| v.finished_at_seconds = Some(0), true),
            (|v| v.finished_at_seconds = None, false),
            (|v| v.version += 1, false),
            (|v| v.guard_id.push('x'), false),
            (|v| v.execution_ref.push('x'), false),
            (|v| v.resource_ref = ResourceRef("project:other".into()), false),
            (|v| v.claim_id.push('x'), false),
            (|v| v.principal_ref.push('x'), false),
            (|v| v.revision += 1, false),
            (|v| v.fence += 1, false),
            (|v| v.started_at_seconds += 1, false),
        ];
        for (change, accepted) in cases {
            let mut saved = finished.clone();
            change(&mut saved);
            let expected = if accepted {
                Ok(ReceiptDecision::Replay(saved.clone()))
            } else {
                Err(proof_error())
            };
            assert_eq!(receipt_decision(&intent, Some(saved)), expected);
        }
    }

    #[test]
    fn new_receipt_table() {
        let intent = evidence();
        for now in [0, 10, 20, u64::MAX] {
            let mut expected = intent.clone();
            expected.finished_at_seconds = Some(now);
            assert_eq!(new_receipt(&intent, now), expected);
        }
    }
}
