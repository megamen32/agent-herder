//! A child that asks through its own form and waits inside its turn.

use super::{question_leader::wait_until, *};

/// The form stays open for every read until somebody settles it.
struct FormChild {
    leader: Arc<QuestionFixture>,
    /// What the child was told, once the form is settled.
    settled: Mutex<Option<String>>,
    /// The person answers in the child before the leader does.
    person_first: bool,
    /// How often the open form was seen.
    seen: std::sync::atomic::AtomicUsize,
}

impl WorkflowCompletionReader for FormChild {
    fn completion(&self, native: &str, last: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
        let verdict = self.leader.completion(native, last);
        if self.person_first {
            self.settled.lock().unwrap().get_or_insert_with(|| "blue, says the person".into());
        }
        verdict
    }

    fn observe(&self, native: &str, _: Option<&str>, last: Option<&str>) -> AskObservation {
        if native.contains("leader") {
            return AskObservation { outcome: self.completion(native, last), ..AskObservation::default() };
        }
        match self.settled.lock().unwrap().clone() {
            Some(told) => AskObservation {
                activity: Some("moved".into()),
                terminal_turn: true,
                outcome: Ok(Some(WorkflowCompletion { message_id: "final".into(), text: format!("Done: {told}") })),
                ..AskObservation::default()
            },
            None => {
                self.seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                AskObservation {
                activity: Some("asking".into()),
                native_question: Some(NativeQuestion {
                    form_id: "form_1".into(),
                    field_key: "q0".into(),
                    message_id: "msg_1".into(),
                    tool_id: "tool_1".into(),
                    question: ChildQuestion { question: "red or blue?".into(), options: vec!["red".into(), "blue".into()] },
                }),
                ..AskObservation::default()
                }
            }
        }
    }

    fn answer_form(&self, _: &str, form: &str, field: &str, text: &str) -> FormReply {
        assert_eq!((form, field), ("form_1", "q0"));
        let mut settled = self.settled.lock().unwrap();
        if settled.is_some() {
            return FormReply::Closed;
        }
        *settled = Some(text.to_owned());
        FormReply::Answered
    }
}

async fn ask(verdict: &str, leader: bool, person_first: bool) -> (Arc<WorkflowApplication>, Arc<FormChild>, String, tempfile::TempDir) {
    let directory = tempfile::tempdir().unwrap();
    let fixture = QuestionFixture::new(&[verdict], "", "");
    let child = Arc::new(FormChild { leader: fixture.clone(), settled: Mutex::new(None), person_first, seen: Default::default() });
    let application = question_host_reading(directory.path(), fixture, child.clone());
    let source = r#"export default async function main() {
        return await ask("pick a color", { route: [{ model: "gpt-6.1-terra", harness: "codex" }], questions: true });
    }"#;
    let leader = leader.then(|| json!({"prompt": "decide for the team"}));
    let job = application.start_run_with_limit("form".into(), source.into(), Value::Null, None, leader).unwrap();
    (application, child, job.id, directory)
}

fn question(application: &WorkflowApplication, id: &str) -> Value {
    let result = application.jobs.get(id).unwrap().and_then(|job| job.result).unwrap_or_default();
    result["dispatch"]["0:agent.ask"]["question"].clone()
}

#[tokio::test]
async fn the_leader_answers_an_open_form_inside_the_same_turn() {
    let (application, child, id, _directory) = ask(r#"{"answer":"blue"}"#, true, false).await;
    let done = terminal_with_ticks(&application, &id).await;
    assert_eq!(done.result, Some(json!("Done: Answer from the workflow leader: blue")), "{:?}", done.state);
    let sent = deliveries(&child.leader.requests());
    assert_eq!(sent.len(), 2, "the task and the leader's turn, no second turn for the child: {sent:?}");
}

#[tokio::test]
async fn a_person_who_answers_first_ends_the_question() {
    let (application, _child, id, _directory) = ask(r#"{"answer":"red"}"#, true, true).await;
    let done = terminal_with_ticks(&application, &id).await;
    assert_eq!(done.result, Some(json!("Done: blue, says the person")), "{:?}", done.state);
    let events = done.metadata.unwrap()["events"].to_string();
    assert!(!events.contains("\"source\":\"leader\""), "{events}");
}

#[tokio::test]
async fn an_escalated_form_stays_open_for_the_person() {
    let (application, child, id, _directory) = ask(r#"{"escalate":"which one do you want?"}"#, true, false).await;
    wait_until(&application, || question(&application, &id)["state"] == "human").await;
    assert_eq!(*child.settled.lock().unwrap(), None);
    *child.settled.lock().unwrap() = Some("red, in the child".into());
    let done = terminal_with_ticks(&application, &id).await;
    assert_eq!(done.result, Some(json!("Done: red, in the child")), "{:?}", done.state);
}

#[tokio::test]
async fn without_a_leader_the_native_form_is_in_the_human_inbox_and_answers_in_place() {
    let (application, child, id, _directory) = ask("", false, false).await;
    wait_until(&application, || question(&application, &id)["state"] == "human").await;
    let runs = application.list_runs(&principal(), None, Some("waiting"), Some(20), Default::default()).unwrap();
    let row = runs.iter().find(|row| row["id"] == id).unwrap();
    let mut questions=row["human_questions"].clone();
    assert!(questions[0].as_object_mut().unwrap().remove("form_key").is_some());
    assert_eq!(questions, json!([{"question_id":"q1","question":"red or blue?","options":["red","blue"],"native_form":true}]));
    assert!(child.settled.lock().unwrap().is_none());
    let answered = application.call(&principal(), catalog::Request::Workflow(catalog::Workflow::Answer {
        instance_ref: None, run_id: id.clone(), question_id: "q1".into(), text: "blue".into()
    })).await.unwrap();
    assert_ne!(answered.is_error,Some(true));
    let done = terminal_with_ticks(&application,&id).await;
    assert_eq!(done.result, Some(json!("Done: Answer from the human: blue")));
    assert_eq!(deliveries(&child.leader.requests()).len(),1,"the answer is a native form reply, not another turn");
}
