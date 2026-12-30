//! A not_claimed refusal is a repeatable one: the same request key must reach
//! the native call again once no dispatcher is live, and stay consumed once one
//! is or once an outcome is recorded.
use super::*;
use crate::{
    application::target::{CreateRequest, RegistryUnavailable, SessionRefIssuer},
    auth::identity::{PrincipalId, VerifiedPrincipal},
    domain::adapter::{NativeReceipt, SendMode},
    domain::address::{InstanceRef, NodeRef, SessionAddress},
    store::{slow_disk::owner_store, v4_fixture},
};
use std::cell::Cell;

fn address() -> SessionAddress {
    SessionAddress {
        instance: InstanceRef { node: NodeRef("node".into()), instance_id: "isolated".into() },
        native_session_id: "native-root".into(),
    }
}

struct Root(InstanceRef);
impl BoundedFreshRootCreate for Root {
    fn instance(&self) -> &InstanceRef { &self.0 }
    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> { Ok(address()) }
}
impl SessionRefIssuer for Root {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> { Ok(SessionRef("issued".into())) }
}
impl ScopeGenerationIssuer for Root {
    fn issue(&self) -> Result<String, ()> { Ok("scope-1".into()) }
}

/// The runner frame's pre-press pace refusal: plainly not sent, with a wait.
struct Pace;
impl BoundedNativeHandoff for Pace {
    fn submit_bounded(&self, _: DispatchPlan, _: &str, _: &RequestKey) -> Result<Admission, SubmitError> {
        Err(SubmitError::DefinitelyNotSent { reason: "deepseek_pace; retry after 3400000 ms".into() })
    }
}

/// A native call that must never be reached twice for one key.
struct Counts(Cell<u32>);
impl BoundedNativeHandoff for Counts {
    fn submit_bounded(&self, plan: DispatchPlan, _: &str, _: &RequestKey) -> Result<Admission, SubmitError> {
        self.0.set(self.0.get() + 1);
        Ok(Admission::from(NativeReceipt { target: plan.target, native_id: "turn-1".into() }))
    }
}

fn stand() -> (ScopedAuthority, ConnectionIdentity, Vec<Grant>) {
    let (_root, path, gate) = v4_fixture();
    drop(gate);
    owner_store(&path);
    let authority = ScopedAuthority::new(path.clone(), path.with_file_name("gate"), "v5-fixture".into()).unwrap();
    let alice = PrincipalId("alice".into());
    let identity = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: alice.clone() }), None);
    let instance = serde_json::to_string(&address().instance).unwrap();
    let grants = [
        PrivateResource::Session(SessionRef("issued".into())),
        PrivateResource::Resource(format!("instance:{instance}")),
    ].map(|resource| Grant { principal: alice.clone(), resource, action: Action::Write });
    let root = Root(address().instance);
    authority.create_fresh_root(&identity, &grants, &root, &root, &root, CreateRequest {
        intent_id: "create", task_id: "create-task", request_key: "create-key",
        specification: "isolated", now: "now", retain_until: "later",
    }).unwrap();
    (authority, identity, grants.to_vec())
}

#[test]
fn a_lost_claim_is_repeatable_with_the_same_key_and_a_recorded_outcome_stops_it() {
    let (authority, identity, grants) = stand();
    let target = address();
    let binding = ReceiptBinding { intent_id: "i", principal: "alice", target_ref: "issued", request_key: "over-pace", address: &target };
    let plan = || DispatchPlan { target: address(), mode: SendMode::Start, expected_turn: None };
    assert_eq!(authority.prepare(&identity, &grants, &binding, "scope-1", &plan(), "message", "task", "now", "later").unwrap().as_deref(), Some("i"));
    assert!(authority.claim(&identity, &grants, &binding, "scope-1", &plan(), "message", "now").unwrap());
    // A concurrent scoped-stop tick consumed the claim before the handoff.
    {
        let (_gate, writer) = authority.lock().unwrap();
        assert_eq!(writer.connection().execute("UPDATE humanstop_dispatches SET phase='stopped',updated_at='tick' WHERE intent_id='i' AND phase='claimed'", []).unwrap(), 1);
    }
    // The refusal said not_claimed, and not_claimed is repeatable: the replay
    // claims again and reaches the native call, which refuses over the limit.
    assert!(authority.claim(&identity, &grants, &binding, "scope-1", &plan(), "message", "now2").unwrap(), "a lost claim must be claimable again with the same key");
    assert!(
        matches!(
            authority.handoff(&identity, &grants, &binding, "scope-1", plan(), "message", "now2", &Pace).unwrap(),
            DurableDispatch::DefinitelyNotSent(_)
        ),
        "the replay reaches the runner and its pace refusal comes back"
    );
    // The pace refusal is a recorded outcome: the key stays consumed.
    assert!(!authority.claim(&identity, &grants, &binding, "scope-1", &plan(), "message", "now3").unwrap());
}

#[test]
fn a_live_claim_or_native_call_blocks_a_replay_but_a_rotated_claim_retires() {
    let (authority, identity, grants) = stand();
    let target = address();
    let binding = ReceiptBinding { intent_id: "i", principal: "alice", target_ref: "issued", request_key: "over-pace", address: &target };
    let plan = || DispatchPlan { target: address(), mode: SendMode::Start, expected_turn: None };
    authority.prepare(&identity, &grants, &binding, "scope-1", &plan(), "message", "task", "now", "later").unwrap().unwrap();
    assert!(authority.claim(&identity, &grants, &binding, "scope-1", &plan(), "message", "now").unwrap());
    // A dispatcher of the live generation holds the claim: the replay refuses.
    assert!(!authority.claim(&identity, &grants, &binding, "scope-1", &plan(), "message", "now2").unwrap());
    {
        let (_gate, writer) = authority.lock().unwrap();
        writer.connection().execute("UPDATE humanstop_dispatches SET phase='handing_off',updated_at='tick' WHERE intent_id='i' AND phase='claimed'", []).unwrap();
    }
    // A native call in flight is never claimed over.
    assert!(!authority.claim(&identity, &grants, &binding, "scope-1", &plan(), "message", "now3").unwrap());
    // The scope rotated and left the old claim dead: a new-scope caller claims
    // over it, the dead claim retires, and exactly one live claim stays.
    {
        let (_gate, writer) = authority.lock().unwrap();
        writer.connection().execute("UPDATE humanstop_dispatches SET phase='claimed',updated_at='tick' WHERE intent_id='i' AND phase='handing_off'", []).unwrap();
        writer.connection().execute("UPDATE humanstop_sessions SET scope_generation='scope-2' WHERE session_ref='issued'", []).unwrap();
    }
    assert!(authority.claim(&identity, &grants, &binding, "scope-2", &plan(), "message", "now4").unwrap());
    {
        let (_gate, writer) = authority.lock().unwrap();
        let retired: i64 = writer.connection().query_row("SELECT COUNT(*) FROM humanstop_dispatches WHERE intent_id='i' AND phase='stopped'", [], |r| r.get(0)).unwrap();
        let live: i64 = writer.connection().query_row("SELECT COUNT(*) FROM humanstop_dispatches WHERE intent_id='i' AND phase='claimed'", [], |r| r.get(0)).unwrap();
        assert_eq!((retired, live), (1, 1), "the dead claim retires, exactly one live claim stays");
    }
    let native = Counts(Cell::new(0));
    assert!(matches!(authority.handoff(&identity, &grants, &binding, "scope-2", plan(), "message", "now4", &native).unwrap(), DurableDispatch::Admitted(_)));
    assert_eq!(native.0.get(), 1, "exactly one native send");
    // The admitted receipt consumes the key for good.
    assert!(!authority.claim(&identity, &grants, &binding, "scope-2", &plan(), "message", "now5").unwrap());
}
