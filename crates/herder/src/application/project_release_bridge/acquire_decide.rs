use super::*;

pub(super) enum Observation<'a> {
    Recorded(&'a AcquireIntent),
    Admission {
        live: bool,
        occupied: bool,
        has_claim: bool,
    },
    Fence(u64),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Decision {
    Replay,
    Busy,
    Quarantine,
    ReadFence,
    Issue(u64),
}

pub(super) fn decide(
    observation: Observation<'_>,
    nonce: &str,
    payload: &AcquirePayload,
) -> Result<Decision> {
    match observation {
        Observation::Recorded(intent) => {
            if intent.version != 1 || intent.claim_id != nonce || &intent.payload != payload {
                Err(BridgeError("idempotency_conflict"))
            } else {
                Ok(Decision::Replay)
            }
        }
        Observation::Admission {
            live,
            occupied,
            has_claim,
        } => {
            if live || occupied {
                Ok(Decision::Busy)
            } else if has_claim {
                Ok(Decision::Quarantine)
            } else {
                Ok(Decision::ReadFence)
            }
        }
        Observation::Fence(fence) if fence >= MAX_FENCE => Err(BridgeError("fence_exhausted")),
        Observation::Fence(fence) => Ok(Decision::Issue(fence)),
    }
}

pub(super) fn new_intent(
    nonce: &str,
    payload: &AcquirePayload,
    fence: u64,
    now: u64,
    duration: u64,
) -> Result<AcquireIntent> {
    Ok(AcquireIntent {
        version: 1,
        claim_id: nonce.into(),
        payload: payload.clone(),
        fence,
        acquired_at_seconds: now,
        expires_at_seconds: now.checked_add(duration).ok_or_else(invalid)?,
    })
}

pub(super) fn validate_intent(intent: &AcquireIntent) -> Result<()> {
    if intent.fence == 0
        || intent.fence > MAX_FENCE
        || intent.expires_at_seconds <= intent.acquired_at_seconds
    {
        Err(config_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> AcquirePayload {
        AcquirePayload {
            project: PathBuf::from("/project"),
            resource_ref: ResourceRef("project:test".into()),
            revision: 1,
            owner: ReleaseOwner {
                host_id: "host".into(),
                harness: "test".into(),
                native_session_id: "session".into(),
                process: None,
            },
            ttl_seconds: 10,
            deployment_target: None,
        }
    }

    #[test]
    fn acquisition_decision_table() {
        let payload = payload();
        let intent = new_intent("nonce", &payload, 1, 10, 10).unwrap();
        let conflict = Err(BridgeError("idempotency_conflict"));
        let mut wrong_version = intent.clone();
        wrong_version.version = 2;
        let mut wrong_nonce = intent.clone();
        wrong_nonce.claim_id = "other".into();
        let mut wrong_payload = intent.clone();
        wrong_payload.payload.revision += 1;
        for (recorded, expected) in [
            (&intent, Ok(Decision::Replay)),
            (&wrong_version, conflict),
            (&wrong_nonce, Err(BridgeError("idempotency_conflict"))),
            (&wrong_payload, Err(BridgeError("idempotency_conflict"))),
        ] {
            assert_eq!(
                decide(Observation::Recorded(recorded), "nonce", &payload),
                expected
            );
        }
        for (live, occupied, has_claim, expected) in [
            (true, false, true, Decision::Busy),
            (false, true, true, Decision::Busy),
            (false, false, true, Decision::Quarantine),
            (false, true, false, Decision::Busy),
            (false, false, false, Decision::ReadFence),
        ] {
            assert_eq!(
                decide(
                    Observation::Admission {
                        live,
                        occupied,
                        has_claim
                    },
                    "nonce",
                    &payload
                ),
                Ok(expected)
            );
        }
        for (fence, expected) in [
            (1, Ok(Decision::Issue(1))),
            (MAX_FENCE - 1, Ok(Decision::Issue(MAX_FENCE - 1))),
            (MAX_FENCE, Err(BridgeError("fence_exhausted"))),
            (MAX_FENCE + 1, Err(BridgeError("fence_exhausted"))),
        ] {
            assert_eq!(
                decide(Observation::Fence(fence), "nonce", &payload),
                expected
            );
        }
    }

    #[test]
    fn new_intent_table() {
        let payload = payload();
        for (now, duration, expected) in [
            (10, 10, Some(20)),
            (u64::MAX - 10, 10, Some(u64::MAX)),
            (u64::MAX - 9, 10, None),
        ] {
            let result = new_intent("nonce", &payload, 7, now, duration);
            match expected {
                Some(expiration) => {
                    let intent = result.unwrap();
                    assert_eq!(intent.version, 1);
                    assert_eq!(intent.claim_id, "nonce");
                    assert_eq!(intent.payload, payload);
                    assert_eq!(intent.fence, 7);
                    assert_eq!(intent.acquired_at_seconds, now);
                    assert_eq!(intent.expires_at_seconds, expiration);
                }
                None => assert_eq!(result.unwrap_err(), invalid()),
            }
        }
    }

    #[test]
    fn intent_soundness_table() {
        let payload = payload();
        for (fence, acquired, expires, expected) in [
            (1, 10, 20, Ok(())),
            (MAX_FENCE, 10, 20, Ok(())),
            (0, 10, 20, Err(config_error())),
            (MAX_FENCE + 1, 10, 20, Err(config_error())),
            (1, 10, 10, Err(config_error())),
            (1, 10, 9, Err(config_error())),
        ] {
            let mut intent = new_intent("nonce", &payload, fence, acquired, 0).unwrap();
            intent.expires_at_seconds = expires;
            assert_eq!(validate_intent(&intent), expected);
        }
    }
}
