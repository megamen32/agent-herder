use super::*;
use std::io::{BufRead,BufReader};
use std::process::{Command,Stdio};

fn scope()->QuestionScope{
    QuestionScope{principal:"verified-owner".into(),instance:"fixture-instance".into(),
        session:"fixture-session".into(),turn:"fixture-turn".into(),connection:"fixture-connection".into()}
}

pub(in crate::adapters::worker) const SCRIPT:&str=r#"
import json,sys,signal
signal.alarm(10)
def read():
    line=sys.stdin.readline()
    assert line, "missing owner stream frame"
    return json.loads(line)
def send(frame):
    print(json.dumps(frame),flush=True)
i=read()
assert i == {"type":"control_request","request_id":"herder-initialize-fixture-connection","request":{"subtype":"initialize"}},i
send({"type":"control_response","response":{"subtype":"success","request_id":i["request_id"],"response":{}}})
u=read()
assert u=={"type":"user","message":{"role":"user","content":[{"type":"text","text":"fixture prompt"}]},"parent_tool_use_id":None,"session_id":"fixture-session"},u
send({"type":"control_request","request_id":"permission","request":{"subtype":"can_use_tool","tool_name":"Write","tool_use_id":"toolu_perm","input":{"file_path":"fixture.txt"}}})
p=read()
assert p=={"type":"control_response","response":{"subtype":"success","request_id":"permission","response":{"behavior":"deny","message":"Tool not approved by worker policy","toolUseID":"toolu_perm"}}},p
questions=[{"question":"Choose a format?","header":"Format","options":[{"label":"Summary","description":"Short"},{"label":"Detailed","description":"Long"}],"multiSelect":False}]
send({"type":"control_request","request_id":"qreq","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"toolu_q","input":{"questions":questions}}})
a=read()
assert a=={"type":"control_response","response":{"subtype":"success","request_id":"qreq","response":{"behavior":"allow","updatedInput":{"questions":questions,"answers":{"Choose a format?":"Detailed"}},"toolUseID":"toolu_q"}}},a
result={"type":"user","session_id":"fixture-session","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_q","content":"fixture","is_error":False}]}}
send(result)
result["tool_use_result"]={"questions":questions,"answers":{"Choose a format?":"Summary"}}
send(result)
result["tool_use_result"]["answers"]["Choose a format?"]="Detailed"
send(result)
send(result)
send({"type":"result","session_id":"fixture-session","subtype":"success","result":"fixture answer"})
"#;

#[cfg(unix)]
#[test]
fn existing_owned_cli_pipe_delivers_question_and_exact_native_readback() {
    // A real subprocess executes only this synthetic protocol fixture. No
    // Claude binary, API/model, user session, credentials or network involved.
    let script=SCRIPT;
    let mut child=Command::new("python3").args(["-u","-c",script]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut reader=BufReader::new(child.stdout.take().unwrap());
    let mut stream=NativeStream::begin(scope(),"fixture prompt".into(),child.stdin.take().unwrap()).unwrap();
    let mut next=|stream:&mut NativeStream<std::process::ChildStdin>|{
        let mut bytes=Vec::new();
        assert_ne!(reader.read_until(b'\n',&mut bytes).unwrap(),0,"fixture closed unexpectedly");
        stream.receive(&bytes).unwrap()
    };
    assert_eq!(next(&mut stream),StreamEvent::Initialized);
    assert_eq!(next(&mut stream),StreamEvent::OrdinaryPermissionDenied(DispatchOutcome::WrittenAwaitingReadback));
    let StreamEvent::Question(ControlEvent::Pending(question))=next(&mut stream) else {panic!("native question missing")};
    // This is the owner queue projection of the actual control request. No
    // transcript inference, process swap, or ordinary permission action.
    assert_eq!(stream.pending(),vec![question.clone()]);
    let answers=BTreeMap::from([("q1".to_owned(),vec!["Detailed".to_owned()])]);
    let mut wrong=scope();wrong.connection="wrong-generation".into();
    assert!(matches!(stream.answer(&wrong,&question.id,&answers),Err(StreamError::Question(QuestionError::InvalidScope))));
    assert_eq!(stream.answer(&scope(),&question.id,&answers).unwrap(),DispatchOutcome::WrittenAwaitingReadback);
    assert!(stream.pending().is_empty());
    assert_eq!(next(&mut stream),StreamEvent::Other); // untyped native output
    assert_eq!(next(&mut stream),StreamEvent::Other); // wrong answer readback
    assert_eq!(next(&mut stream),StreamEvent::Question(ControlEvent::NativeResolved(question.id)));
    assert_eq!(next(&mut stream),StreamEvent::Other); // duplicate receipt
    assert_eq!(next(&mut stream),StreamEvent::Question(ControlEvent::Closed));
    stream.close();
    assert!(child.wait().unwrap().success());
}

#[test]
fn rejected_initialization_and_foreign_ack_never_emit_a_prompt() {
    use std::sync::{Arc,Mutex};
    #[derive(Clone,Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);
    impl Write for Sink{
        fn write(&mut self,bytes:&[u8])->io::Result<usize>{self.0.lock().unwrap().extend_from_slice(bytes);Ok(bytes.len())}
        fn flush(&mut self)->io::Result<()>{Ok(())}
    }
    let sink=Sink::default();
    let mut stream=NativeStream::begin(scope(),"fixture prompt".into(),sink.clone()).unwrap();
    let unrelated=json!({"type":"control_response","response":{"subtype":"success","request_id":"other","response":{}}});
    assert_eq!(stream.receive(&serde_json::to_vec(&unrelated).unwrap()).unwrap(),StreamEvent::Other);
    let rejected=json!({"type":"control_response","response":{"subtype":"error","request_id":"herder-initialize-fixture-connection","error":"fixture rejected"}});
    assert!(matches!(stream.receive(&serde_json::to_vec(&rejected).unwrap()),Err(StreamError::InitializationRejected)));
    let output=String::from_utf8(sink.0.lock().unwrap().clone()).unwrap();
    assert_eq!(output.lines().count(),1);
    assert!(!output.contains("fixture prompt"));
}


#[cfg(unix)]
#[test]
fn large_ordinary_frames_preserve_owned_question_budget() {
    // The native CLI can emit ordinary tool data larger than a question.
    // Test at the real owned JSONL subprocess boundary, including escaped
    // prompts, and prove that the bigger stream budget is not a bigger
    // question/cancellation/readback authority budget.
    let script = r#"
import json,sys,signal
signal.alarm(10)
def read():
    line=sys.stdin.readline()
    assert line
    return json.loads(line)
def send(frame):
    print(json.dumps(frame),flush=True)
i=read()
send({"type":"control_response","response":{"subtype":"success","request_id":i["request_id"],"response":{}}})
u=read()
assert u["type"]=="user" and u["session_id"]=="fixture-session"
assert u["message"]["content"][0]["text"]=="Long\n\\\""*10000
large="x"*100000
send({"type":"assistant","session_id":"fixture-session","message":{"content":[{"type":"text","text":large}]}})
send({"type":"user","session_id":"fixture-session","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"ordinary-tool","content":large}]}})
send({"type":"control_request","request_id":"ordinary-permission","request":{"subtype":"can_use_tool","tool_name":"Write","tool_use_id":"ordinary-write","input":{"content":large}}})
assert read()["response"]["response"]["behavior"]=="deny"
questions=[{"question":"Choose?","header":"Choice","options":[{"label":"Yes","description":"Yes"},{"label":"No","description":"No"}],"multiSelect":False}]
send({"type":"control_request","request_id":"qreq","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"toolu_q","input":{"questions":questions}}})
answer=read()
assert answer["response"]["response"]["updatedInput"]["answers"]=={"Choose?":"Yes"}
receipt={"type":"user","session_id":"fixture-session","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_q","content":"fixture","is_error":False}]},"tool_use_result":{"questions":questions,"answers":{"Choose?":"Yes"}}}
send(dict(receipt,padding=large))
send(receipt)
send({"type":"result","session_id":"fixture-session","subtype":"success","result":large})
"#;
    let mut child=Command::new("python3").args(["-u","-c",script])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
    let mut reader=BufReader::new(child.stdout.take().unwrap());
    let mut stream=NativeStream::begin(scope(),"Long\n\\\"".repeat(10000),child.stdin.take().unwrap()).unwrap();
    let mut next=|stream:&mut NativeStream<std::process::ChildStdin>|{
        let mut bytes=Vec::new();
        assert_ne!(reader.read_until(b'\n',&mut bytes).unwrap(),0,"fixture closed unexpectedly");
        stream.receive(&bytes).unwrap()
    };
    assert_eq!(next(&mut stream),StreamEvent::Initialized);
    assert_eq!(next(&mut stream),StreamEvent::Other);
    assert_eq!(next(&mut stream),StreamEvent::Other);
    assert_eq!(next(&mut stream),StreamEvent::OrdinaryPermissionDenied(DispatchOutcome::WrittenAwaitingReadback));
    let StreamEvent::Question(ControlEvent::Pending(question))=next(&mut stream) else {panic!("native question missing")};
    let answers=BTreeMap::from([("q1".to_owned(),vec!["Yes".to_owned()])]);
    assert_eq!(stream.answer(&scope(),&question.id,&answers).unwrap(),DispatchOutcome::WrittenAwaitingReadback);
    assert_eq!(next(&mut stream),StreamEvent::Other); // oversized receipt is not authority
    assert_eq!(next(&mut stream),StreamEvent::Question(ControlEvent::NativeResolved(question.id)));
    assert_eq!(next(&mut stream),StreamEvent::Question(ControlEvent::Closed));
    stream.close();
    assert!(child.wait().unwrap().success());
}

#[test]
fn oversized_structured_control_is_not_authority() {
    let mut stream=NativeStream::begin(scope(),"fixture prompt".into(),Vec::new()).unwrap();
    let initialized=json!({"type":"control_response","response":{"subtype":"success","request_id":"herder-initialize-fixture-connection","response":{}}});
    assert_eq!(stream.receive(&serde_json::to_vec(&initialized).unwrap()).unwrap(),StreamEvent::Initialized);
    let valid=json!({"type":"control_request","request_id":"qreq","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"toolu_q","input":{"questions":[{"question":"Choose?","header":"Choice","options":[{"label":"Yes","description":"Yes"},{"label":"No","description":"No"}],"multiSelect":false}]}}});
    let mut oversized=valid.clone();
    oversized["request"]["input"]["padding"]=json!("x".repeat(100000));
    assert!(stream.receive(&serde_json::to_vec(&oversized).unwrap()).is_err());
    assert!(stream.pending().is_empty());
    let StreamEvent::Question(ControlEvent::Pending(question))=stream.receive(&serde_json::to_vec(&valid).unwrap()).unwrap() else {panic!("native question missing")};
    let cancel=json!({"type":"control_cancel_request","request_id":"qreq","padding":"x".repeat(100000)});
    assert!(stream.receive(&serde_json::to_vec(&cancel).unwrap()).is_err());
    assert_eq!(stream.pending(),vec![question.clone()]);
    let exact=json!({"type":"control_cancel_request","request_id":"qreq"});
    assert_eq!(stream.receive(&serde_json::to_vec(&exact).unwrap()).unwrap(),StreamEvent::Question(ControlEvent::NativeCancelled(question.id)));
}
