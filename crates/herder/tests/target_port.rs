use herder::{application::target, auth, domain, store};

use auth::identity::{
    Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
};
use domain::adapter::{
    Admission, DispatchPlan, NativeReceipt, NativeSessionControl, NativeSessionReader, Observation,
    ReadError, RequestKey, SendCommand, SendMode, SessionActivity, SessionSnapshot, SubmitError,
};
use domain::address::{
    Authorization, Availability, Capability, CapabilityVersion, InstanceRef, NodeRef,
    SessionAddress, SessionRef, Support,
};
use std::cell::Cell;
use target::{DeliverRequest, RegistryUnavailable, SessionRegistry, TargetError};

fn address(node: &str) -> SessionAddress {
    SessionAddress {
        instance: InstanceRef {
            node: NodeRef(node.into()),
            instance_id: "profile".into(),
        },
        native_session_id: "native".into(),
    }
}
struct Registry {
    address: SessionAddress,
    offline: bool,
}
impl SessionRegistry for Registry {
    fn resolve(&self, session: &SessionRef) -> Result<Option<SessionAddress>, RegistryUnavailable> {
        if self.offline {
            Err(RegistryUnavailable)
        } else if session.0 == "opaque" {
            Ok(Some(self.address.clone()))
        } else {
            Ok(None)
        }
    }
}
struct Fake {
    reads: Cell<usize>,
    sends: Cell<usize>,
    snapshot_address: SessionAddress,
}
impl NativeSessionReader for Fake {
    async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        self.reads.set(self.reads.get() + 1);
        Ok(SessionSnapshot {
            address: self.snapshot_address.clone(),
            human_stop: false,
            activity: SessionActivity::Idle,
            capabilities: vec![Capability {
                name: "deliver.start".into(),
                version: CapabilityVersion {
                    adapter_version: "1".into(),
                    capability_version: "1".into(),
                },
                supported: Support::Supported,
                available: Availability::Available,
                authorized: Authorization::Authorized,
            }],
        })
    }
    async fn reconcile(&self, _: &NativeReceipt) -> Result<Observation, ReadError> {
        panic!("not used")
    }
}
impl NativeSessionControl for Fake {
    async fn submit(
        &self,
        plan: DispatchPlan,
        _: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        assert_eq!(key.0, "key");
        self.sends.set(self.sends.get() + 1);
        Ok(Admission::from(NativeReceipt {
            target: plan.target,
            native_id: "fake-turn".into(),
        }))
    }
}

fn request(session: &SessionRef) -> DeliverRequest<'_> {
    DeliverRequest {
        session,
        intent_id: "i",
        task_id: "t",
        request_key: "key",
        message: "fixture",
        sender: None,
        command: SendCommand {
            mode: SendMode::Start,
        },
        now: "now",
        retain_until: "later",
    }
}

#[tokio::test]
async fn delivery_requires_authority_exact_instance_and_snapshot_before_fake_submit() {
    let a = address("node-a");
    let b = address("node-b");
    let registry = Registry {
        address: a.clone(),
        offline: false,
    };
    let session = SessionRef("opaque".into());
    let other = SessionRef("foreign".into());
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("p".into()),
        }),
        None,
    );
    let grants = [
        Grant {
            principal: PrincipalId("p".into()),
            resource: PrivateResource::Session(session.clone()),
            action: Action::Write,
        },
        Grant {
            principal: PrincipalId("p".into()),
            resource: PrivateResource::Session(other.clone()),
            action: Action::Write,
        },
    ];
    let native = Fake {
        reads: Cell::new(0),
        sends: Cell::new(0),
        snapshot_address: a.clone(),
    };
    let mut writer = store::Writer::temporary().unwrap();
    assert_eq!(
        target::deliver(
            &registry,
            &a.instance,
            &identity,
            &[],
            &mut writer,
            &native,
            request(&session)
        )
        .await,
        Err(TargetError::Unauthorized)
    );
    assert_eq!(
        target::deliver(
            &registry,
            &a.instance,
            &identity,
            &grants,
            &mut writer,
            &native,
            request(&other)
        )
        .await,
        Err(TargetError::NotFound)
    );
    assert_eq!(
        target::deliver(
            &registry,
            &b.instance,
            &identity,
            &grants,
            &mut writer,
            &native,
            request(&session)
        )
        .await,
        Err(TargetError::WrongInstance)
    );
    let offline = Registry {
        address: a.clone(),
        offline: true,
    };
    assert_eq!(
        target::deliver(
            &offline,
            &a.instance,
            &identity,
            &grants,
            &mut writer,
            &native,
            request(&session)
        )
        .await,
        Err(TargetError::RegistryUnavailable)
    );
    assert_eq!(native.reads.get(), 0);
    assert_eq!(native.sends.get(), 0);
    let wrong = Fake {
        reads: Cell::new(0),
        sends: Cell::new(0),
        snapshot_address: b.clone(),
    };
    assert_eq!(
        target::deliver(
            &registry,
            &a.instance,
            &identity,
            &grants,
            &mut writer,
            &wrong,
            request(&session)
        )
        .await,
        Err(TargetError::SnapshotMismatch)
    );
    assert_eq!(wrong.sends.get(), 0);
    assert_eq!(
        target::verify_created_target(&registry, &session, &a.instance, &b),
        Err(TargetError::CreateReceiptMismatch)
    );
    assert_eq!(
        target::verify_created_target(&registry, &session, &a.instance, &a),
        Ok(a.clone())
    );
    // The positive one-submit and duplicate cases moved to the scoped
    // authority integration test with the same scenario name.
    assert_eq!(
        target::deliver(
            &registry,
            &a.instance,
            &identity,
            &grants,
            &mut writer,
            &native,
            request(&session)
        )
        .await,
        Err(TargetError::Store)
    );
    assert_eq!(
        target::deliver(
            &registry,
            &a.instance,
            &identity,
            &grants,
            &mut writer,
            &native,
            request(&session)
        )
        .await,
        Err(TargetError::Store)
    );
    assert_eq!(native.sends.get(), 0);
}

/// A status read that could not tell the activity is read again before the delivery goes on (live 23.12: an ask to a chat
/// that had just finished a turn was refused for `activity_unknown`, the next read said idle).
struct Flaky {
    unknown_reads: usize,
    reads: Cell<usize>,
}
impl NativeSessionReader for Flaky {
    async fn snapshot(&self, address: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        let n = self.reads.get();
        self.reads.set(n + 1);
        Ok(SessionSnapshot {
            address: address.clone(),
            human_stop: false,
            activity: if n < self.unknown_reads { SessionActivity::Unknown } else { SessionActivity::Idle },
            capabilities: vec![],
        })
    }
    async fn reconcile(&self, _: &NativeReceipt) -> Result<Observation, ReadError> {
        panic!("not used")
    }
}

#[tokio::test]
async fn an_unknown_activity_is_read_again_and_a_later_answer_wins() {
    let a = address("node-a");
    let once = Flaky { unknown_reads: 1, reads: Cell::new(0) };
    let snapshot = target::settled_snapshot(&once, &a, std::time::Duration::ZERO).await.unwrap();
    assert!(matches!(snapshot.activity, SessionActivity::Idle));
    assert_eq!(once.reads.get(), 2);
    let always = Flaky { unknown_reads: usize::MAX, reads: Cell::new(0) };
    let snapshot = target::settled_snapshot(&always, &a, std::time::Duration::ZERO).await.unwrap();
    assert!(matches!(snapshot.activity, SessionActivity::Unknown), "still unknown: the caller decides");
    assert_eq!(always.reads.get(), 1 + target::UNKNOWN_RETRIES, "the repeats are bounded");
    let idle = Flaky { unknown_reads: 0, reads: Cell::new(0) };
    target::settled_snapshot(&idle, &a, std::time::Duration::ZERO).await.unwrap();
    assert_eq!(idle.reads.get(), 1, "a known activity is read once");
}
