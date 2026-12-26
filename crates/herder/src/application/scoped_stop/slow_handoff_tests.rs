use super::*;
use crate::{
    application::target::{CreateRequest, RegistryUnavailable, SessionRefIssuer},
    auth::identity::{PrincipalId, VerifiedPrincipal},
    domain::adapter::{NativeReceipt, SendMode},
    domain::address::{InstanceRef, NodeRef, SessionAddress},
    store::{durability::REACHED, slow_disk::{SLOW, SlowDisk, owner_store}, v4_fixture},
};
use std::{cell::Cell, time::{Duration, Instant}};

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

/// What the harness sees when the message arrives: how often the log had
/// reached the disk by then.
struct Native(Cell<u32>);
impl BoundedNativeHandoff for Native {
    fn submit_bounded(&self, plan: DispatchPlan, _: &str, _: &RequestKey) -> Result<Admission, SubmitError> {
        self.0.set(REACHED.get());
        Ok(Admission::from(NativeReceipt { target: plan.target, native_id: "turn-1".into() }))
    }
}

/// Sending one message commits four times. None of them may keep the one writer
/// for a slow disk, and the intent must be on the disk before the message leaves.
#[test]
fn sending_a_message_does_not_hold_the_writer_for_a_slow_disk() {
    let (_root, path, gate) = v4_fixture();
    drop(gate);
    let disk = SlowDisk::under(path.parent().unwrap());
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
    let (target, native) = (address(), Native(Cell::new(0)));
    let binding = ReceiptBinding { intent_id: "i", principal: "alice", target_ref: "issued", request_key: "k", address: &target };
    let plan = || DispatchPlan { target: address(), mode: SendMode::Start, expected_turn: None };
    let before = REACHED.get();
    // Far above what the calls themselves take, also on a loaded machine.
    let slow = SLOW * 10;
    disk.delay(slow);
    let start = Instant::now();
    let prepared = authority.prepare(&identity, &grants, &binding, "scope-1", &plan(), "message", "task", "now", "later");
    let claimed = authority.claim(&identity, &grants, &binding, "scope-1", &plan(), "message", "now");
    let sent = authority.handoff(&identity, &grants, &binding, "scope-1", plan(), "message", "now", &native);
    let elapsed = start.elapsed();
    disk.delay(Duration::ZERO);
    assert_eq!(prepared.unwrap().as_deref(), Some("i"));
    assert!(claimed.unwrap());
    assert!(matches!(sent.unwrap(), DurableDispatch::Admitted(_)));
    assert!(elapsed < slow, "the writer was held for {elapsed:?}");
    assert!(native.0.get() > before, "the message left before its intent was on the disk");
    // The next user of the same writer waits for the disk again.
    let (_gate, writer) = authority.lock().unwrap();
    let synchronous: i64 = writer.connection().query_row("PRAGMA synchronous", [], |r| r.get(0)).unwrap();
    assert_eq!(synchronous, 2);
}

#[test]
fn uncertain_rename_does_not_block_delivery_but_spoofed_delivery_key_does() {
    use crate::{adapters::ahap_contract::Target, application::scoped_stop::session_rename::{Change,Rename}, store::intents::NewIntent};
    let (_root,path,gate)=v4_fixture();
    drop(gate);
    let authority=ScopedAuthority::new(path.clone(),path.with_file_name("gate"),"v5-fixture".into()).unwrap();
    let alice=PrincipalId("alice".into());
    let identity=ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal{id:alice.clone()}),None);
    let session=SessionRef("issued".into());
    let instance=address().instance;
    let grants=[
      Grant{principal:alice.clone(),resource:PrivateResource::Session(session.clone()),action:Action::Write},
      Grant{principal:alice.clone(),resource:PrivateResource::Session(session.clone()),action:Action::Read},
      Grant{principal:alice.clone(),resource:PrivateResource::Resource(format!("instance:{}",serde_json::to_string(&instance).unwrap())),action:Action::Write},
    ];
    let root=Root(instance.clone());
    authority.create_fresh_root(&identity,&grants,&root,&root,&root,CreateRequest{
        intent_id:"create",task_id:"create-task",request_key:"create-key",specification:"isolated",now:"now",retain_until:"later",
    }).unwrap();
    let target=Target{host_id:"node".into(),harness:"opencode".into(),session_id:"native-root".into()};
    let result=authority.session_rename(&identity,&grants,Rename{session:&session,instance:&instance,target:&target,
      change:Some(Change{operation:"11111111-2222-4333-8444-555555555555",previous:"old",title:"new",prior_unknown_acknowledged:false})},
      ||true,||Ok(serde_json::json!({"id":"native-root","hostId":"node","harness":"opencode","title":"old"})),|_|Err(())).unwrap();
    assert_eq!(result["state"],"unknown");
    let destination=address();
    let binding=ReceiptBinding{intent_id:"mcp-delivery-intent:after-rename",principal:"alice",target_ref:"issued",request_key:"message-after-rename",address:&destination};
    let plan=||DispatchPlan{target:address(),mode:SendMode::Start,expected_turn:None};
    let now=chrono::Utc::now().to_rfc3339();
    assert_eq!(authority.prepare(&identity,&grants,&binding,"scope-1",&plan(),"message","task-after-rename",&now,"9999-12-31T23:59:59Z").unwrap().as_deref(),Some(binding.intent_id));
    assert!(authority.claim(&identity,&grants,&binding,"scope-1",&plan(),"message",&now).unwrap());
    assert!(matches!(authority.handoff(&identity,&grants,&binding,"scope-1",plan(),"message",&now,&Native(Cell::new(0))).unwrap(),DurableDispatch::Admitted(_)));
    // A caller controls the request key, not the generated intent namespace.
    let mut w=Writer::open_file(&path).unwrap();
    w.prepare_intent(&NewIntent{intent_id:"mcp-delivery-intent:spoof",task_id:"task:spoof",principal:"alice",target:"issued",
      request_key:"panel-rename-v1:aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee",payload_hash:"sha256-dispatch-v1:spoof",now:&now,retain_until:"9999-12-31T23:59:59Z"}).unwrap();
    w.connection().execute("UPDATE intents SET state='unknown' WHERE intent_id='mcp-delivery-intent:spoof'",[]).unwrap();
    drop(w);
    let next=ReceiptBinding{intent_id:"mcp-delivery-intent:next",request_key:"next",..binding};
    assert_eq!(authority.prepare(&identity,&grants,&next,"scope-1",&plan(),"message","task-next",&now,"9999-12-31T23:59:59Z").unwrap(),None);
}
