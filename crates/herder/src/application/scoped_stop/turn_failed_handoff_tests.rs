use super::*;
use crate::{
    application::{
        reconcile::Reconciliation,
        target::{CreateRequest, RegistryUnavailable, SessionRefIssuer},
    },
    auth::identity::{PrincipalId, VerifiedPrincipal},
    domain::{
        adapter::{
            NativeReceipt, NativeSessionReader, Observation, ReadError, SendMode, SessionSnapshot,
        },
        address::{InstanceRef, NodeRef, SessionAddress},
    },
    store::{slow_disk::owner_store, v4_fixture},
};
use std::cell::{Cell,RefCell};

fn address() -> SessionAddress {
    SessionAddress {
        instance: InstanceRef {
            node: NodeRef("fixture-node".into()),
            instance_id: "fixture-instance".into(),
        },
        native_session_id: "fixture-session".into(),
    }
}
struct Root(InstanceRef);
impl BoundedFreshRootCreate for Root {
    fn instance(&self) -> &InstanceRef {
        &self.0
    }
    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
        Ok(address())
    }
}
impl SessionRefIssuer for Root {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
        Ok(SessionRef("fixture-issued".into()))
    }
}
impl ScopeGenerationIssuer for Root {
    fn issue(&self) -> Result<String, ()> {
        Ok("scope-1".into())
    }
}
struct Failed {
    calls: Cell<usize>,
    with_receipt: bool,
    reconcile_first: Option<(ScopedAuthority,ConnectionIdentity,Vec<Grant>)>,
    conflicting_receipt: bool,
    prior_receipt: RefCell<Option<String>>,
    prior_result: RefCell<Option<String>>,
}
struct RecoverFixture;
impl NativeSessionReader for RecoverFixture {
    async fn snapshot(&self,_:&SessionAddress)->Result<SessionSnapshot,ReadError>{panic!("receipt recovery fixture must use exact key")}
    async fn recover_admission(&self,target:&SessionAddress,key:&RequestKey)->Result<Option<NativeReceipt>,ReadError>{
        assert_eq!(*target,address());assert_eq!(key.0,"k");
        Ok(Some(NativeReceipt{target:target.clone(),native_id:"fixture-receipt".into()}))
    }
    async fn reconcile(&self,receipt:&NativeReceipt)->Result<Observation,ReadError>{
        Ok(Observation::Confirmed{receipt:receipt.clone()})
    }
}
impl BoundedNativeHandoff for Failed {
    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        _: &str,
        _: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.calls.set(self.calls.get() + 1);
        // Reconciliation may run after the native input appears, before the
        // original bounded handoff reports its terminal failed-turn reason.
        if let Some((authority,identity,grants))=&self.reconcile_first {
            let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let recovered=runtime.block_on(authority.reconcile_delivery_task(identity,grants,"task",&RecoverFixture)).unwrap();
            assert_eq!(recovered,Reconciliation::Confirmed(NativeReceipt{target:plan.target.clone(),native_id:"fixture-receipt".into()}));
            let snapshot=authority.read_snapshot().unwrap();
            let (raw,result):(String,String)=snapshot.connection().query_row("SELECT i.native_receipt,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.intent_id='i'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!(serde_json::from_str::<serde_json::Value>(&result).unwrap()["structuredContent"]["outcome"],"confirmed");
            *self.prior_receipt.borrow_mut()=Some(raw);
            *self.prior_result.borrow_mut()=Some(result);
        }
        Err(SubmitError::TurnFailed {
            receipt: self.with_receipt.then(|| NativeReceipt {
                target: plan.target,
                native_id: if self.conflicting_receipt {"conflicting-receipt"} else {"fixture-receipt"}.into(),
            }),
            reason: "exact failed-turn reason".into(),
        })
    }
}
struct NeverRead;
impl NativeSessionReader for NeverRead {
    async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        panic!("terminal task must not read native")
    }
    async fn reconcile(&self, _: &NativeReceipt) -> Result<Observation, ReadError> {
        panic!("terminal task must not reconcile native")
    }
}

#[test]
fn confirmed_delivery_failed_turn_survives_reopen_without_native_read_or_replay() {
    for (reconcile_first,with_receipt,conflicting_receipt) in [
        (false,false,false),(false,true,false),(true,false,false),(true,true,false),(true,true,true),
    ] {
        let effective_receipt=with_receipt||reconcile_first;
        let (_root, path, gate) = v4_fixture();
        drop(gate);
        owner_store(&path);
        let authority = ScopedAuthority::new(
            path.clone(),
            path.with_file_name("gate"),
            "v5-fixture".into(),
        )
        .unwrap();
        let alice = PrincipalId("alice".into());
        let identity = ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal { id: alice.clone() }),
            None,
        );
        let instance = serde_json::to_string(&address().instance).unwrap();
        let session = PrivateResource::Session(SessionRef("fixture-issued".into()));
        let grants = [
            Grant {
                principal: alice.clone(),
                resource: session.clone(),
                action: Action::Write,
            },
            Grant {
                principal: alice.clone(),
                resource: session,
                action: Action::Read,
            },
            Grant {
                principal: alice.clone(),
                resource: PrivateResource::Resource(format!("instance:{instance}")),
                action: Action::Write,
            },
        ];
        let root = Root(address().instance);
        authority
            .create_fresh_root(
                &identity,
                &grants,
                &root,
                &root,
                &root,
                CreateRequest {
                    intent_id: "create",
                    task_id: "create-task",
                    request_key: "create-key",
                    specification: "isolated",
                    now: "now",
                    retain_until: "later",
                },
            )
            .unwrap();
        let target = address();
        let native = Failed {
            calls: Cell::new(0),
            with_receipt,
            reconcile_first:reconcile_first.then(||(authority.clone(),identity.clone(),grants.to_vec())),
            conflicting_receipt,
            prior_receipt:RefCell::new(None),
            prior_result:RefCell::new(None),
        };
        let binding = ReceiptBinding {
            intent_id: "i",
            principal: "alice",
            target_ref: "fixture-issued",
            request_key: "k",
            address: &target,
        };
        let plan = || DispatchPlan {
            target: address(),
            mode: SendMode::Start,
            expected_turn: None,
        };
        assert_eq!(
            authority
                .prepare(
                    &identity,
                    &grants,
                    &binding,
                    "scope-1",
                    &plan(),
                    "message",
                    "task",
                    "now",
                    "later"
                )
                .unwrap()
                .as_deref(),
            Some("i")
        );
        assert!(
            authority
                .claim(
                    &identity,
                    &grants,
                    &binding,
                    "scope-1",
                    &plan(),
                    "message",
                    "now"
                )
                .unwrap()
        );
        let result = authority
            .handoff(
                &identity,
                &grants,
                &binding,
                "scope-1",
                plan(),
                "message",
                "now",
                &native,
            );
        if conflicting_receipt {
            assert!(result.is_err(),"a contradictory later receipt must never refine the admitted effect");
            let snapshot=authority.read_snapshot().unwrap();
            let (raw,result):(String,String)=snapshot.connection().query_row("SELECT i.native_receipt,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.intent_id='i'",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!(Some(raw),*native.prior_receipt.borrow());
            assert_eq!(Some(result),*native.prior_result.borrow());
            drop(snapshot);
            assert!(!authority.claim(&identity,&grants,&binding,"scope-1",&plan(),"message","now").unwrap());
            let _=authority.handoff(&identity,&grants,&binding,"scope-1",plan(),"message","now",&native);
            assert_eq!(native.calls.get(),1);
            continue;
        }
        assert!(
            matches!(result.unwrap(),DurableDispatch::TurnFailed{receipt,reason} if receipt.is_some()==effective_receipt && reason=="exact failed-turn reason")
        );
        drop(authority);
        let authority = ScopedAuthority::new(
            path.clone(),
            path.with_file_name("gate"),
            "v5-fixture".into(),
        )
        .unwrap();
        let stored_task = authority
            .get_delivery_task(&identity, &grants, "task")
            .unwrap()
            .unwrap();
        let serialized = serde_json::to_string(&stored_task).unwrap();
        assert!(
            serialized.contains("exact failed-turn reason")
                && serialized.contains("native_turn_failed")
                && serialized.contains("forbidden"),
            "{serialized}"
        );
        let snapshot = authority.read_snapshot().unwrap();
        let (state,phase,raw,receipt):(String,String,String,Option<String>)=snapshot.connection().query_row("SELECT i.state,d.phase,t.result_json,i.native_receipt FROM intents i JOIN tasks t ON t.task_id=i.task_id JOIN humanstop_dispatches d ON d.intent_id=i.intent_id WHERE i.intent_id='i'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
        assert_eq!((state.as_str(), phase.as_str()), ("confirmed", "finished"));
        assert_eq!(receipt.is_some(), effective_receipt);
        if reconcile_first {assert_eq!(receipt,*native.prior_receipt.borrow());}
        let body = super::turn_failed::stored(Some(&raw)).unwrap();
        if reconcile_first {
            assert_eq!(body["previous_admission_result_json"].as_str(),native.prior_result.borrow().as_deref());
            assert_eq!(body["reconciliation"]["kind"],"native_admission");
        }
        assert_eq!(body["admitted"], true);
        assert_eq!(body["nonRetryable"], true);
        assert_eq!(body["effect"], "confirmed");
        assert_eq!(body["outcome"], "turn_failed");
        assert_eq!(body["reason"], "exact failed-turn reason");
        assert_eq!(
            body["native_receipt_id"].as_str(),
            effective_receipt.then_some("fixture-receipt")
        );
        for ours in [false, true] {
            for waits in [0, 100] {
                assert!(!matches!(
                    crate::domain::auto_continue::pending(
                        ours,
                        false,
                        Some(&state),
                        effective_receipt,
                        waits
                    ),
                    crate::domain::auto_continue::Pending::NotSent
                        | crate::domain::auto_continue::Pending::Unproven
                ));
            }
        }
        drop(snapshot);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let reconciled = runtime
            .block_on(authority.reconcile_delivery_task(&identity, &grants, "task", &NeverRead))
            .unwrap();
        assert_eq!(
            reconciled,
            if effective_receipt {
                Reconciliation::Confirmed(NativeReceipt {
                    target: target.clone(),
                    native_id: "fixture-receipt".into(),
                })
            } else {
                Reconciliation::ReceiptAbsent
            }
        );
        assert!(
            !authority
                .claim(
                    &identity,
                    &grants,
                    &binding,
                    "scope-1",
                    &plan(),
                    "message",
                    "now"
                )
                .unwrap()
        );
        let _ = authority.handoff(
            &identity,
            &grants,
            &binding,
            "scope-1",
            plan(),
            "message",
            "now",
            &native,
        );
        assert_eq!(native.calls.get(), 1);
        assert_eq!(
            serde_json::to_string(
                &authority
                    .get_delivery_task(&identity, &grants, "task")
                    .unwrap()
                    .unwrap()
            )
            .unwrap(),
            serialized
        );
    }
}
