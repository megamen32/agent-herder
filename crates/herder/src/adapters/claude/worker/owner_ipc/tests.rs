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
