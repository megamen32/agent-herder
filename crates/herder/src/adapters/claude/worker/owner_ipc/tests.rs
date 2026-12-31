use super::*;
use crate::{
    adapters::claude::native_questions::QuestionDispatcher,
    auth::identity::PrincipalId,
    domain::address::{InstanceRef,NodeRef},
};
use serde_json::json;
use std::process::Stdio;

const CHILD_MODE:&str="HERDER_CLAUDE_QUESTION_IPC_FIXTURE";
fn owner()->VerifiedPrincipal{VerifiedPrincipal{id:PrincipalId("fixture-principal".into())}}
fn address()->SessionAddress{
    SessionAddress{instance:InstanceRef{node:NodeRef("fixture-host".into()),instance_id:"fixture-instance".into()},
        native_session_id:"fixture-session".into()}
}
fn selections()->Selections{BTreeMap::from([("q1".into(),vec!["Detailed".into()])])}
fn exact_request()->serde_json::Value{
    json!({"type":"control_request","request_id":"fixture-request","request":{
        "subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"toolu_fixture",
        "input":{"questions":[{"question":"Choose a format?","header":"Format","options":[
            {"label":"Summary","description":"Short"},{"label":"Detailed","description":"Long"}],
            "multiSelect":false}]}
    }})
}

fn fixture(mode:&str)->Command{
    let mut command=Command::new(std::env::current_exe().unwrap());
    command.args(["--exact","adapters::claude::owner_ipc::tests::fake_child","--nocapture"])
        .env_clear().env(CHILD_MODE,mode).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::inherit());
    command
}

/// Runs only when the parent explicitly starts this same synthetic test
/// executable. It adopts the one inherited anonymous FD from that spawn.
#[test]
fn fake_child(){
    let Ok(mode)=env::var(CHILD_MODE) else{return;};
    let raw:RawFd=env::var(FD_ENV).unwrap().parse().unwrap();
    // SAFETY: this test is the exact trusted child entrypoint configured by
    // OwnerChannel::spawn, and owns its sole inherited anonymous endpoint.
    let mut child=unsafe{ChildChannel::from_inherited(&address(),"fixture-turn","fixture-generation")}.unwrap();
    ensure_cloexec(raw).expect("nested CLI must not inherit owner endpoint");
    child.pipe.timeouts(Some(Duration::from_secs(5))).unwrap();
    if mode=="close"{
        assert_eq!(child.receive().unwrap(),None);
        return;
    }
    if mode=="hold"{
        let _=child.receive();
        // The dead-helper opposite: this helper lives until the parent closes.
        while !child.ready().unwrap(){std::thread::sleep(Duration::from_millis(20));}
        return;
    }
    if mode=="exit"{
        // Gone right after the handshake, like a killed helper under a
        // living runner: the registered parent endpoint sees EOF.
        let _=child.receive();
        return;
    }
    if mode=="native-actor" {
        super::super::worker::turn::verify_native_actor_fixture(child);
        return;
    }
    let scope=child.dispatcher_scope();
    assert_eq!(scope.principal,"fixture-principal");
    assert_eq!(scope.session,"fixture-session");
    assert_eq!(scope.turn,"fixture-turn");
    assert_eq!(scope.connection,"fixture-generation");
    let mut native=QuestionDispatcher::new(scope.clone(),Vec::<u8>::new()).unwrap();
    let frame=exact_request();
    let ControlEvent::Pending(question)=native.observe(&serde_json::to_vec(&frame).unwrap()).unwrap()
        else{panic!("expected authentic-shaped question")};
    child.publish(ControlEvent::Pending(question.clone())).unwrap();
    let Some(OwnerCommand::Answer{id,selections:answer})=child.receive().unwrap() else{panic!("missing exact answer")};
    assert_eq!(id,question.id);assert_eq!(answer,selections());
    let outcome=native.answer(&scope,&id,&answer).unwrap();
    assert_eq!(outcome,DispatchOutcome::WrittenAwaitingReadback);
    child.submitted(&id,outcome).unwrap();
    let receipt=json!({"type":"user","session_id":"fixture-session","message":{"role":"user","content":[
        {"type":"tool_result","tool_use_id":"toolu_fixture","content":"fixture","is_error":false}]},
        "tool_use_result":{"questions":frame["request"]["input"]["questions"],"answers":{"Choose a format?":"Detailed"}}});
    let event=native.observe(&serde_json::to_vec(&receipt).unwrap()).unwrap();
    assert_eq!(event,ControlEvent::NativeResolved(id));
    child.publish(event).unwrap();
    // Dropping the child endpoint and exiting the test process releases the
    // final peer; the parent must see EOF, not a lingering socket.
}

#[test]
fn inherited_anonymous_socket_binds_exact_owner_and_reports_native_receipt(){
    let (mut channel,mut child)=OwnerChannel::spawn(fixture("answer"),&owner(),&address(),"fixture-turn","fixture-generation").unwrap();
    channel.pipe.timeouts(Some(Duration::from_secs(5))).unwrap();
    let Some(OwnerEvent::Pending(question))=channel.receive().unwrap() else{panic!("expected pending event")};
    assert_eq!(channel.pending().next(),Some(&question));
    let foreign=VerifiedPrincipal{id:PrincipalId("foreign".into())};
    assert!(channel.answer(&foreign,&address(),"fixture-turn","fixture-generation",&question.id,selections()).is_err());
    assert!(channel.answer(&owner(),&address(),"fixture-turn","wrong-generation",&question.id,selections()).is_err());
    let mut foreign_address=address();foreign_address.instance.node=NodeRef("foreign-host".into());
    assert!(channel.answer(&owner(),&foreign_address,"fixture-turn","fixture-generation",&question.id,selections()).is_err());
    assert_eq!(channel.answer(&owner(),&address(),"fixture-turn","fixture-generation",&question.id,selections()).unwrap(),
        OwnerDispatch::QueuedAwaitingChild);
    assert!(channel.answer(&owner(),&address(),"fixture-turn","fixture-generation",&question.id,selections()).is_err());
    assert!(channel.pending().next().is_none());
    assert_eq!(channel.receive().unwrap(),Some(OwnerEvent::Submitted{id:question.id.clone(),outcome:DispatchOutcome::WrittenAwaitingReadback}));
    assert_eq!(channel.receive().unwrap(),Some(OwnerEvent::NativeResolved(question.id)));
    assert!(child.wait().unwrap().success());
    assert_eq!(channel.receive().unwrap(),None);
}

#[test]
fn parent_close_is_visible_as_child_eof_and_no_answer_is_invented(){
    let (channel,mut child)=OwnerChannel::spawn(fixture("close"),&owner(),&address(),"fixture-turn","fixture-generation").unwrap();
    drop(channel);
    assert!(child.wait().unwrap().success());
}

#[test]
fn child_rejects_foreign_expected_turn_and_parent_closes_failed_handshake(){
    assert!(OwnerChannel::spawn(fixture("close"),&owner(),&address(),"foreign-turn","fixture-generation").is_err());
}

#[test]
fn registered_owned_native_turn_projects_and_answers_real_child_stream() {
    use crate::adapters::claude::worker::registry::Registry;
    use std::sync::{Arc,atomic::{AtomicUsize,Ordering}};
    let changes=Arc::new(AtomicUsize::new(0));
    let observed=Arc::clone(&changes);
    let registry=Registry::new(Arc::new(move||{observed.fetch_add(1,Ordering::Relaxed);}));
    let (channel,mut child)=OwnerChannel::spawn(fixture("native-actor"),&owner(),&address(),
        "fixture-turn","fixture-generation").unwrap();
    registry.register("fixture-session".into(),"fixture-turn".into(),channel).unwrap();
    let deadline=std::time::Instant::now()+Duration::from_secs(8);
    let form=loop {
        if let Some(form)=registry.pending(&owner(),&address(),"fixture-turn","fixture-generation").unwrap().into_iter().next(){break form;}
        assert!(std::time::Instant::now()<deadline,"native question not projected");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(changes.load(Ordering::Relaxed)>0);
    let wrong=VerifiedPrincipal{id:PrincipalId("wrong".into())};
    assert!(registry.pending(&wrong,&address(),"fixture-turn","fixture-generation").is_err());
    assert!(registry.answer(&wrong,&address(),"fixture-turn","fixture-generation",&form.id,selections()).is_err());
    assert!(registry.answer(&owner(),&address(),"fixture-turn","wrong",&form.id,selections()).is_err());
    assert_eq!(registry.answer(&owner(),&address(),"fixture-turn","fixture-generation",&form.id,selections()).unwrap(),
        OwnerDispatch::QueuedAwaitingChild);
    assert!(registry.answer(&owner(),&address(),"fixture-turn","fixture-generation",&form.id,selections()).is_err());
    while !registry.resolved(&owner(),&address(),"fixture-turn","fixture-generation",&form.id).unwrap(){
        assert!(std::time::Instant::now()<deadline,"native typed receipt missing");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(child.wait().unwrap().success());
    assert!(changes.load(Ordering::Relaxed)>=3);
}

#[test]
fn a_dead_process_entry_yields_one_resume_and_a_live_one_never_does(){
    use crate::adapters::claude::worker::registry::Registry;
    use std::sync::Arc;
    // A live helper's open channel never yields a second process.
    let registry=Registry::new(Arc::new(||{}));
    let (channel,mut live)=OwnerChannel::spawn(fixture("hold"),&owner(),&address(),
        "fixture-turn","fixture-generation").unwrap();
    registry.register("fixture-session".into(),"fixture-turn".into(),channel).unwrap();
    assert!(!registry.claim_resume("fixture-session","fixture-turn",false).unwrap());
    drop(registry);
    assert!(live.wait().unwrap().success());
    // The closed entry of the dead helper yields exactly one resume and is
    // replaced: the resumed generation registers the same key again.
    let registry=Registry::new(Arc::new(||{}));
    let (channel,mut dead)=OwnerChannel::spawn(fixture("exit"),&owner(),&address(),
        "fixture-turn","fixture-generation").unwrap();
    registry.register("fixture-session".into(),"fixture-turn".into(),channel).unwrap();
    assert!(dead.wait().unwrap().success());
    let deadline=std::time::Instant::now()+Duration::from_secs(5);
    while !registry.claim_resume("fixture-session","fixture-turn",false).unwrap(){
        assert!(std::time::Instant::now()<deadline,"the dead helper's entry never yielded the resume");
        std::thread::sleep(Duration::from_millis(10));
    }
    let (replacement,mut next)=OwnerChannel::spawn(fixture("hold"),&owner(),&address(),
        "fixture-turn","fixture-generation").unwrap();
    registry.register("fixture-session".into(),"fixture-turn".into(),replacement).unwrap();
    assert!(!registry.claim_resume("fixture-session","fixture-turn",false).unwrap());
    drop(registry);
    assert!(next.wait().unwrap().success());
}
