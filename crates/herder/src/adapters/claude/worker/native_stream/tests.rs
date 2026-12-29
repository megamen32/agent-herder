use super::*;
use std::io::{BufRead,BufReader};
use std::process::{Command,Stdio};

fn scope()->QuestionScope{
    QuestionScope{principal:"verified-owner".into(),instance:"fixture-instance".into(),
        session:"fixture-session".into(),turn:"fixture-turn".into(),connection:"fixture-connection".into()}
}

pub(in crate::adapters::claude) const SCRIPT:&str=r#"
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
