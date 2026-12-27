use super::*;
use crate::domain::address::{CapabilityVersion, InstanceRef, NodeRef};
use std::cell::Cell;

fn address() -> SessionAddress {
    SessionAddress {
        instance: InstanceRef {
            node: NodeRef("node".into()),
            instance_id: "profile".into(),
        },
        native_session_id: "session".into(),
    }
}
pub(super) fn snapshot(activity: SessionActivity) -> SessionSnapshot {
    SessionSnapshot {
        address: address(),
        human_stop: false,
        activity,
        capabilities: [SendMode::Current, SendMode::Queue, SendMode::Start]
            .into_iter()
            .map(|mode| Capability {
                name: mode.capability_name().into(),
                version: CapabilityVersion {
                    adapter_version: "1".into(),
                    capability_version: "1".into(),
                },
                supported: Support::Supported,
                available: Availability::Available,
                authorized: Authorization::Authorized,
            })
            .collect(),
    }
}
#[test]
fn decisions_preserve_mode_target_and_turn_and_refuse_unsafe_states() {
    let cases = [
        (
            SessionActivity::Idle,
            SendMode::Current,
            Err(DecisionError::ModeRequiresBusy),
        ),
        (SessionActivity::Idle, SendMode::Start, Ok(None)),
        (SessionActivity::Idle, SendMode::Queue, Ok(None)),
        (SessionActivity::ColdPreparable, SendMode::Queue, Ok(None)),
        (
            SessionActivity::ColdPreparable,
            SendMode::Start,
            Err(DecisionError::ModeRequiresIdle),
        ),
        (
            SessionActivity::ColdPreparable,
            SendMode::Current,
            Err(DecisionError::ModeRequiresBusy),
        ),
        (
            SessionActivity::Busy {
                turn_id: "t1".into(),
            },
            SendMode::Current,
            Ok(Some("t1".into())),
        ),
        (
            SessionActivity::Busy {
                turn_id: "t1".into(),
            },
            SendMode::Queue,
            Ok(None),
        ),
        (
            SessionActivity::Busy {
                turn_id: "t1".into(),
            },
            SendMode::Start,
            Err(DecisionError::ModeRequiresIdle),
        ),
        (
            SessionActivity::Busy { turn_id: "".into() },
            SendMode::Current,
            Err(DecisionError::MissingTurnId),
        ),
        (
            SessionActivity::Unknown,
            SendMode::Queue,
            Err(DecisionError::ActivityUnknown),
        ),
    ];
    for (activity, mode, expected) in cases {
        let s = snapshot(activity);
        let actual = decide_send(&s, &SendCommand { mode });
        assert_eq!(
            actual,
            expected.map(|expected_turn| DispatchPlan {
                target: s.address.clone(),
                mode,
                expected_turn
            })
        );
    }
    let mut s = snapshot(SessionActivity::Idle);
    s.human_stop = true;
    assert_eq!(
        decide_send(
            &s,
            &SendCommand {
                mode: SendMode::Start
            }
        ),
        Err(DecisionError::Stopped)
    );
    s.human_stop = false;
    s.capabilities[2].supported = Support::Unsupported;
    assert_eq!(
        decide_send(
            &s,
            &SendCommand {
                mode: SendMode::Start
            }
        ),
        Err(DecisionError::UnsupportedMode(SendMode::Start))
    );
    s.capabilities[2].supported = Support::Supported;
    s.capabilities[2].available = Availability::Unavailable;
    assert_eq!(
        decide_send(
            &s,
            &SendCommand {
                mode: SendMode::Start
            }
        ),
        Err(DecisionError::Unavailable)
    );
    s.capabilities[2].available = Availability::Available;
    s.capabilities[2].authorized = Authorization::Denied;
    assert_eq!(
        decide_send(
            &s,
            &SendCommand {
                mode: SendMode::Start
            }
        ),
        Err(DecisionError::Denied)
    );
}

struct FakeControl {
    written: Cell<usize>,
    fail_after_write: bool,
}
impl NativeSessionControl for FakeControl {
    async fn submit(
        &self,
        plan: DispatchPlan,
        _message: &str,
        _key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        if !self.fail_after_write {
            return Err(SubmitError::DefinitelyNotSent {
                reason: "connection unavailable".into(),
            });
        }
        self.written.set(self.written.get() + 1);
        Err(SubmitError::OutcomeUnknown {
            receipt: Some(NativeReceipt {
                target: plan.target,
                native_id: "receipt".into(),
            }),
            reason: "connection lost after write".into(),
        })
    }
}
#[tokio::test]
async fn fake_submit_distinguishes_never_sent_from_unknown_after_write() {
    let plan = decide_send(
        &snapshot(SessionActivity::Idle),
        &SendCommand {
            mode: SendMode::Start,
        },
    )
    .unwrap();
    let before = FakeControl {
        written: Cell::new(0),
        fail_after_write: false,
    };
    assert!(matches!(
        before
            .submit(plan.clone(), "hello", &RequestKey("key".into()))
            .await,
        Err(SubmitError::DefinitelyNotSent { .. })
    ));
    assert_eq!(before.written.get(), 0);
    let after = FakeControl {
        written: Cell::new(0),
        fail_after_write: true,
    };
    assert!(matches!(
        after.submit(plan, "hello", &RequestKey("key".into())).await,
        Err(SubmitError::OutcomeUnknown {
            receipt: Some(_),
            ..
        })
    ));
    assert_eq!(after.written.get(), 1);
}
