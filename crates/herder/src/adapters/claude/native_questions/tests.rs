use super::*;
use std::io;
use std::sync::{Arc, Mutex};

fn scope() -> QuestionScope {
    QuestionScope {principal:"owner".into(), instance:"fixture".into(), session:"native-session".into(),
        turn:"native-turn".into(), connection:"owned-generation".into()}
}

#[derive(Clone, Default)]
struct Stream(Arc<Mutex<Vec<u8>>>);
impl Write for Stream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> { Ok(()) }
}
impl Stream {
    fn frames(&self) -> Vec<Value> {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap().lines()
            .map(|line|serde_json::from_str(line).unwrap()).collect()
    }
}

// These are the SDK 0.3.207 control_request / can_use_tool JSON fields,
// not a fictional permission prompt. The answer envelope mirrors its
// handleControlRequest/processControlRequest methods.
fn request() -> Value {
    json!({"type":"control_request","request_id":"req-1","request":{
        "subtype":"can_use_tool","tool_name":"AskUserQuestion","tool_use_id":"toolu_fixture",
        "input":{"questions":[
            {"question":"Choose a format?","header":"Format","options":[
                {"label":"Summary","description":"Short"},
                {"label":"Detailed","description":"Long","preview":"ignored in UI"}],"multiSelect":false},
            {"question":"Choose sections?","header":"Sections","options":[
                {"label":"Intro","description":"First"},
                {"label":"Conclusion","description":"Last"}],"multiSelect":true}
        ]}
    }})
}

fn observe<W: Write>(dispatcher: &mut QuestionDispatcher<W>, frame: &Value) -> Result<ControlEvent,QuestionError> {
    dispatcher.observe(&serde_json::to_vec(frame).unwrap())
}
fn question<W: Write>(dispatcher: &mut QuestionDispatcher<W>) -> PendingQuestion {
    match observe(dispatcher,&request()).unwrap() {
        ControlEvent::Pending(question)=>question,
        _=>panic!("expected typed question"),
    }
}
fn selections() -> BTreeMap<String,Vec<String>> {
    BTreeMap::from([("q1".into(),vec!["Detailed".into()]),
        ("q2".into(),vec!["Intro".into(),"Conclusion".into()])])
}

#[test]
fn exact_callback_is_written_on_bound_stream_and_is_not_reported_as_resolved() {
    let sink = Stream::default();
    let mut dispatcher = QuestionDispatcher::new(scope(),sink.clone()).unwrap();
    let pending = question(&mut dispatcher);
    assert_eq!(pending.fields[0].options,["Summary","Detailed"]);
    assert!(!pending.fields[0].allow_free_text);
    assert!(pending.fields[1].multi_select);
    assert_eq!(observe(&mut dispatcher,&request()).unwrap(),ControlEvent::AlreadyObserved);
    assert!(sink.frames().is_empty());
    assert_eq!(dispatcher.answer(&scope(),&pending.id,&selections()).unwrap(),DispatchOutcome::WrittenAwaitingReadback);
    assert_eq!(sink.frames(),vec![json!({"type":"control_response","response":{
        "subtype":"success","request_id":"req-1","response":{"behavior":"allow",
        "updatedInput":{"questions":request()["request"]["input"]["questions"],"answers":{
            "Choose a format?":"Detailed","Choose sections?":"Intro, Conclusion"}},
        "toolUseID":"toolu_fixture"}
    }})]);
    assert_eq!(dispatcher.answer(&scope(),&pending.id,&selections()),Err(QuestionError::NotPending));
    assert_eq!(observe(&mut dispatcher,&request()).unwrap(),ControlEvent::AlreadyObserved);
    let mut alternate_request=request();alternate_request["request_id"]=json!("req-2");
    assert_eq!(observe(&mut dispatcher,&alternate_request).unwrap(),ControlEvent::AlreadyObserved);
    assert_eq!(sink.frames().len(),1);
}

#[test]
fn foreign_scope_invalid_answers_and_unrelated_approval_cannot_write() {
    let sink=Stream::default();
    let mut dispatcher=QuestionDispatcher::new(scope(),sink.clone()).unwrap();
    let mut permission=request();permission["request"]["tool_name"]=json!("Write");
    assert_eq!(observe(&mut dispatcher,&permission).unwrap(),ControlEvent::Other);
    let pending=question(&mut dispatcher);
    let mut foreign=scope();foreign.connection="replacement-process".into();
    assert_eq!(dispatcher.answer(&foreign,&pending.id,&selections()),Err(QuestionError::InvalidScope));
    let mut foreign=scope();foreign.principal="delegate".into();
    assert_eq!(dispatcher.answer(&foreign,&pending.id,&selections()),Err(QuestionError::InvalidScope));
    for invalid in [
        BTreeMap::from([("q1".into(),vec!["Detailed".into()])]),
        BTreeMap::from([("q1".into(),vec!["arbitrary free text".into()]),("q2".into(),vec!["Intro".into()])]),
        BTreeMap::from([("q1".into(),vec!["Summary".into(),"Detailed".into()]),("q2".into(),vec!["Intro".into()])]),
        BTreeMap::from([("q1".into(),vec!["Detailed".into()]),("q2".into(),vec!["Intro".into(),"Intro".into()])]),
    ] {
        assert_eq!(dispatcher.answer(&scope(),&pending.id,&invalid),Err(QuestionError::InvalidAnswer));
    }
    assert!(sink.frames().is_empty());
    assert_eq!(dispatcher.questions().count(),1);
}

#[test]
fn native_cancel_or_process_close_retires_question_without_emitting_answer() {
    let sink=Stream::default();
    let mut dispatcher=QuestionDispatcher::new(scope(),sink.clone()).unwrap();
    let pending=question(&mut dispatcher);
    assert_eq!(observe(&mut dispatcher,&json!({"type":"control_cancel_request","request_id":"req-1"})).unwrap(),
        ControlEvent::NativeCancelled(pending.id.clone()));
    assert_eq!(dispatcher.answer(&scope(),&pending.id,&selections()),Err(QuestionError::NotPending));
    assert_eq!(observe(&mut dispatcher,&request()).unwrap(),ControlEvent::AlreadyObserved);
    let mut request2=request();request2["request_id"]=json!("req-2");request2["request"]["tool_use_id"]=json!("toolu_fixture2");
    let ControlEvent::Pending(next)=observe(&mut dispatcher,&request2).unwrap() else { panic!("expected second request") };
    assert_eq!(observe(&mut dispatcher,&json!({"type":"result","session_id":"native-session"})).unwrap(),ControlEvent::Closed);
    assert_eq!(dispatcher.decline(&scope(),&next.id),Err(QuestionError::Closed));
    assert!(sink.frames().is_empty());
}

#[test]
fn a_report_of_lost_jobs_keeps_questions_open_and_the_real_result_closes_them() {
    let sink=Stream::default();
    let mut dispatcher=QuestionDispatcher::new(scope(),sink.clone()).unwrap();
    // Claude Code 2.1.333 resumed after a former turn left a background command.
    let lost=json!({"type":"result","subtype":"success","is_error":false,"num_turns":0,"result":"",
        "session_id":"native-session","modelUsage":{},"origin":{"kind":"task-notification"}});
    assert_eq!(observe(&mut dispatcher,&lost).unwrap(),ControlEvent::Other);
    let pending=question(&mut dispatcher);
    let real=json!({"type":"result","subtype":"success","result":"done","session_id":"native-session"});
    assert_eq!(observe(&mut dispatcher,&real).unwrap(),ControlEvent::Closed);
    assert_eq!(observe(&mut dispatcher,&request()),Err(QuestionError::Closed));
    assert_eq!(dispatcher.decline(&scope(),&pending.id),Err(QuestionError::Closed));
}

#[test]
fn malformed_ambiguous_and_replayed_shape_is_never_an_actionable_answer() {
    for mutate in [
        ("duplicate",json!("Choose a format?")),
        ("prefill",json!({"Choose a format?":"Summary"})),
        ("foreign",json!("another-session")),
        ("comma",json!("Intro, and More")),
    ] {
        let sink=Stream::default();
        let mut dispatcher=QuestionDispatcher::new(scope(),sink.clone()).unwrap();
        let mut frame=request();
        match mutate.0 {
            "duplicate"=>frame["request"]["input"]["questions"][1]["question"]=mutate.1,
            "prefill"=>frame["request"]["input"]["answers"]=mutate.1,
            "foreign"=>frame["session_id"]=mutate.1,
            _=>frame["request"]["input"]["questions"][1]["options"][0]["label"]=mutate.1,
        }
        assert!(observe(&mut dispatcher,&frame).is_err());
        assert_eq!(dispatcher.questions().count(),0);
        assert!(sink.frames().is_empty());
    }
    let sink=Stream::default();
    let mut dispatcher=QuestionDispatcher::new(scope(),sink.clone()).unwrap();let pending=question(&mut dispatcher);
    let mut altered=request();altered["request"]["input"]["questions"][0]["question"]=json!("Altered?");
    assert_eq!(observe(&mut dispatcher,&altered),Err(QuestionError::AmbiguousRequest));
    assert_eq!(dispatcher.questions().count(),0);
    assert_eq!(dispatcher.answer(&scope(),&pending.id,&selections()),Err(QuestionError::Closed));
    assert!(sink.frames().is_empty());
}

struct BrokenStream {
    writes: Arc<Mutex<usize>>,
}
impl Write for BrokenStream {
    fn write(&mut self,_:&[u8])->io::Result<usize>{
        *self.writes.lock().unwrap()+=1;
        Err(io::Error::other("lost response transport"))
    }
    fn flush(&mut self)->io::Result<()> {Ok(())}
}
#[test]
fn lost_write_never_replays_even_when_same_native_request_returns() {
    let writes=Arc::new(Mutex::new(0));
    let mut dispatcher=QuestionDispatcher::new(scope(),BrokenStream{writes:writes.clone()}).unwrap();
    let pending=question(&mut dispatcher);
    assert_eq!(dispatcher.answer(&scope(),&pending.id,&selections()).unwrap(),DispatchOutcome::WriteUnconfirmed);
    assert_eq!(observe(&mut dispatcher,&request()).unwrap(),ControlEvent::AlreadyObserved);
    assert_eq!(dispatcher.answer(&scope(),&pending.id,&selections()),Err(QuestionError::NotPending));
    assert_eq!(*writes.lock().unwrap(),1);
}

#[test]
fn only_explicit_decline_returns_deny_for_exact_question_and_no_permission_updates() {
    let sink=Stream::default();
    let mut dispatcher=QuestionDispatcher::new(scope(),sink.clone()).unwrap();let pending=question(&mut dispatcher);
    assert_eq!(dispatcher.decline(&scope(),&pending.id).unwrap(),DispatchOutcome::WrittenAwaitingReadback);
    assert_eq!(sink.frames(),vec![json!({"type":"control_response","response":{
        "subtype":"success","request_id":"req-1","response":{
            "behavior":"deny","message":"User declined the question","toolUseID":"toolu_fixture"}
    }})]);
}


#[test]
fn cancel_before_replay_does_not_arm_stale_form_and_empty_input_defaults_are_harmless() {
    let sink=Stream::default();
    let mut dispatcher=QuestionDispatcher::new(scope(),sink.clone()).unwrap();
    assert_eq!(observe(&mut dispatcher,&json!({"type":"control_cancel_request","request_id":"req-1"})).unwrap(),ControlEvent::Other);
    assert_eq!(observe(&mut dispatcher,&request()).unwrap(),ControlEvent::AlreadyObserved);
    let mut next=request(); next["request_id"]=json!("new");next["request"]["tool_use_id"]=json!("toolu_new");
    next["request"]["input"]["answers"]=json!({});
    assert!(matches!(observe(&mut dispatcher,&next),Ok(ControlEvent::Pending(_))));
    assert!(sink.frames().is_empty());
}

fn exact_readback()->Value {
    json!({"type":"user","session_id":"native-session","message":{"role":"user","content":[
        {"type":"tool_result","tool_use_id":"toolu_fixture","content":"fixture","is_error":false}
    ]},"tool_use_result":{"questions":request()["request"]["input"]["questions"],
        "answers":{"Choose a format?":"Detailed","Choose sections?":"Intro, Conclusion"}}})
}

#[test]
fn ambiguous_write_can_be_reconciled_only_by_exact_native_readback() {
    let writes=Arc::new(Mutex::new(0));
    let mut dispatcher=QuestionDispatcher::new(scope(),BrokenStream{writes:writes.clone()}).unwrap();
    let pending=question(&mut dispatcher);
    assert_eq!(dispatcher.answer(&scope(),&pending.id,&selections()).unwrap(),DispatchOutcome::WriteUnconfirmed);
    let mut wrong=exact_readback();wrong["session_id"]=json!("foreign-session");
    assert_eq!(observe(&mut dispatcher,&wrong).unwrap(),ControlEvent::Other);
    let mut wrong=exact_readback();wrong["message"]["content"][0]["tool_use_id"]=json!("foreign-tool");
    assert_eq!(observe(&mut dispatcher,&wrong).unwrap(),ControlEvent::Other);
    assert_eq!(observe(&mut dispatcher,&exact_readback()).unwrap(),ControlEvent::NativeResolved(pending.id));
    assert_eq!(observe(&mut dispatcher,&exact_readback()).unwrap(),ControlEvent::Other);
    assert_eq!(*writes.lock().unwrap(),1);
}

#[test]
fn native_cancel_after_write_never_accepts_late_tool_result_as_resolution() {
    let sink=Stream::default();
    let mut dispatcher=QuestionDispatcher::new(scope(),sink.clone()).unwrap();
    let pending=question(&mut dispatcher);
    dispatcher.answer(&scope(),&pending.id,&selections()).unwrap();
    let cancelled=json!({"type":"control_cancel_request","request_id":"req-1"});
    assert_eq!(observe(&mut dispatcher,&cancelled).unwrap(),ControlEvent::NativeCancelled(pending.id));
    assert_eq!(observe(&mut dispatcher,&exact_readback()).unwrap(),ControlEvent::Other);
    assert_eq!(sink.frames().len(),1);
}

#[test]
fn only_a_result_of_task_notification_reports_lost_jobs() {
    for (frame, expected) in [
        (json!({"type":"result","result":"","origin":{"kind":"task-notification"}}), true),
        (json!({"type":"result","result":"done"}), false),
        (json!({"type":"result","origin":{"kind":"user"}}), false),
        (json!({"type":"system","origin":{"kind":"task-notification"}}), false),
    ] {
        assert_eq!(lost_jobs_report(&frame), expected, "{frame}");
    }
}
