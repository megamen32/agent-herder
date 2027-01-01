use super::*;

#[tokio::test]
async fn run_args_and_trigger_events_reach_main() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .start_run(
            "echo-args".into(),
            "export default async function main(args: { repos: string[] }) {\n  return { count: args.repos.length, first: args.repos[0] };\n}".into(),
            json!({"repos": ["a", "b"]}),
        )
        .unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result, Some(json!({"count": 2, "first": "a"})));

    let string_job = application
        .start_run(
            "string-args".into(),
            "export default async function main(args: { first: string }) { return { first: args.first }; }"
                .into(),
            json!(r#"{"first":"decoded"}"#),
        )
        .unwrap();
    let string_done = terminal(&application, &string_job.id).await;
    assert_eq!(string_done.state, JobState::Completed, "{string_done:?}");
    assert_eq!(string_done.result, Some(json!({"first": "decoded"})));

    let saved = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Save {
                instance_ref: None,
                name: "hooked".into(),
                source: Some("export const on = { webhook: { source: \"test\" } };\nexport default async function main(event: { payload: { id: number } }) {\n  const t = await now();\n  return { id: event.payload.id, t };\n}".into()),
                triggers: None,
                expected_revision: None,
                keep_days: None,
            }),
        )
        .await
        .unwrap();
    assert_ne!(saved.is_error, Some(true), "{saved:?}");
    let runs = application
        .trigger_event(&json!({"source":"test","event":"push","payload":{"id":7}}))
        .unwrap();
    let done = terminal(&application, &runs[0].id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result.unwrap()["id"], json!(7));
    let automation = application
        .workflows
        .list_automations(Some("hooked"))
        .unwrap()
        .remove(0);
    application
        .workflows
        .set_automation(&automation.automation_ref, automation.revision, false)
        .unwrap();
    assert!(
        application
            .trigger_event(&json!({"source":"test","event":"push","payload":{"id":8}}))
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        application
            .list_runs(&principal(), Some("hooked"), None, None, Default::default())
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn structured_ask_corrects_in_the_same_child_session() {
    let directory = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let answers = Arc::new(Mutex::new(std::collections::VecDeque::from([
        r#"{"wrong":true}"#.to_owned(),
        r#"{"ok":true}"#.to_owned(),
    ])));
    let application = Arc::new(
        WorkflowApplication::open(&directory.path().join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: Arc::new(RecordingChild(Arc::clone(&requests))),
                create_resolver: None,
                deliver: Arc::new(RecordingChild(Arc::clone(&requests))),
                mcp: RelayLink::off(RelayOffReason::NoPin),
                callback: None,
                reader: Arc::new(SequenceCompletion(answers)),
                instance_ref: "test-instance".into(),
                cwd: directory.path().to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            }),
    );
    let job = application
        .start_run(
            "structured".into(),
            r#"export default async function main() {
                    return await ask("return json", { schema: {
                        type: "object", additionalProperties: false, required: ["ok"],
                        properties: { ok: { type: "boolean" } }
                    }, route: [{ model: "gpt-6.1-terra", harness: "codex" }] });
                }"#
            .into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal_with_ticks(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result, Some(json!({"ok": true})));
    let requests = requests.lock().unwrap();
    assert_eq!(requests.len(), 3, "create, initial, correction");
    assert_eq!(requests[1]["session_ref"], json!("recorded-session"));
    assert_eq!(requests[2]["session_ref"], json!("recorded-session"));
    assert!(
        requests[1]["request_key"]
            .as_str()
            .unwrap()
            .ends_with(":0:agent.ask:g0")
    );
    assert!(
        requests[2]["request_key"]
            .as_str()
            .unwrap()
            .ends_with(":0:agent.ask:schema:1")
    );
}

pub(super) async fn wait_until(application: &Arc<WorkflowApplication>, check: impl Fn() -> bool) {
    for _ in 0..1000 {
        application.tick();
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition was not reached");
}

#[tokio::test]
async fn leader_answers_child_question_in_the_same_session() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = QuestionFixture::new(
        &[r#"{"answer":"blue"}"#],
        r#"{"question":"red or blue?","options":["red","blue"]}"#,
        "Blue it is.",
    );
    let application = question_host(directory.path(), fixture.clone());
    let job = application
        .start_run_with_limit(
            "leadered".into(),
            r#"export default async function main() {
                    return await ask("pick a color", { route: [{ model: "gpt-6.1-terra", harness: "codex" }] });
                }"#
            .into(),
            Value::Null,
            None,
            Some(json!({"prompt": "decide for the team"})),
        )
        .unwrap();
    let done = terminal_with_ticks(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result.unwrap(), json!("Blue it is."));
    let requests = fixture.requests();
    // One leader session created for the run and kept.
    assert_eq!(
        requests
            .iter()
            .filter(|request| request["kind"] == "create"
                && request["name"]
                    .as_str()
                    .unwrap_or_default()
                    .ends_with("_leader"))
            .count(),
        1
    );
    let deliveries = deliveries(&requests);
    // The child prompt carries the question preamble.
    assert!(deliveries.iter().any(|delivery| {
        delivery["session_ref"].as_str().unwrap_or_default() != "wf_leader-session"
            && delivery["message"].as_str().is_some_and(|message| {
                message.contains("If you cannot continue without a decision")
            })
    }));
    // The question went to the leader session as one turn.
    let leader_turn = deliveries
        .iter()
        .find(|delivery| {
            delivery["session_ref"]
                .as_str()
                .is_some_and(|session| session.ends_with("_leader-session"))
        })
        .expect("leader never received the question");
    assert!(
        leader_turn["request_key"]
            .as_str()
            .unwrap()
            .starts_with("wf-leaderq:")
    );
    assert!(
        leader_turn["message"]
            .as_str()
            .unwrap()
            .contains("red or blue?")
    );
    // The leader's answer landed in the SAME child session.
    let answer = deliveries
        .iter()
        .find(|delivery| {
            delivery["request_key"]
                .as_str()
                .unwrap_or_default()
                .starts_with("wf-answer:")
        })
        .expect("child never received the answer");
    assert_ne!(answer["session_ref"], leader_turn["session_ref"]);
    assert!(
        answer["message"]
            .as_str()
            .unwrap()
            .contains("Answer from the workflow leader: blue")
    );
}

#[tokio::test]
async fn escalated_question_resolves_through_workflow_answer() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = QuestionFixture::new(
        &[r#"{"escalate":"which region should I deploy to?"}"#],
        r#"{"question":"which region?"}"#,
        "Deployed to eu-west.",
    );
    let application = question_host(directory.path(), fixture.clone());
    let job = application
        .start_run_with_limit(
            "escalated".into(),
            r#"export default async function main() {
                    return await ask("deploy", { route: [{ model: "gpt-6.1-terra", harness: "codex" }] });
                }"#
            .into(),
            Value::Null,
            None,
            Some(json!({"prompt": "you are the leader"})),
        )
        .unwrap();
    let run_id = job.id.clone();
    wait_until(&application, || {
        application
            .jobs
            .get(&run_id)
            .ok()
            .flatten()
            .and_then(|job| job.result)
            .map(|result| {
                result["dispatch"]["0:agent.ask"]["question"]["state"] == json!("human")
            })
            .unwrap_or(false)
    })
    .await;
    let status = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Status {
                instance_ref: None,
                run_id: run_id.clone(),
            }),
        )
        .await
        .unwrap();
    let run = status.structured_content.unwrap()["run"].clone();
    assert_eq!(run["waiting_for"]["waiting_for"], json!("human"));
    assert_eq!(run["waiting_for"]["question_id"], json!("q1"));
    assert_eq!(run["waiting_for"]["text"], json!("which region?"));
    let answered = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Answer {
                instance_ref: None,
                run_id: run_id.clone(),
                question_id: "q1".into(),
                text: "eu-west".into(),
            }),
        )
        .await
        .unwrap();
    assert_ne!(answered.is_error, Some(true), "{answered:?}");
    let done = terminal_with_ticks(&application, &run_id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result.unwrap(), json!("Deployed to eu-west."));
    let deliveries = deliveries(&fixture.requests());
    let answer = deliveries
        .iter()
        .find(|delivery| {
            delivery["request_key"]
                .as_str()
                .unwrap_or_default()
                .starts_with("wf-answer:")
        })
        .unwrap();
    assert!(
        answer["message"]
            .as_str()
            .unwrap()
            .contains("Answer from the human: eu-west")
    );
    // The leader learns the human's decision as context.
    assert!(deliveries.iter().any(|delivery| {
        delivery["request_key"]
            .as_str()
            .unwrap_or_default()
            .starts_with("wf-escalation:")
            && delivery["message"]
                .as_str()
                .unwrap_or_default()
                .contains("eu-west")
    }));
}

#[tokio::test]
async fn question_without_leader_waits_for_the_human() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = QuestionFixture::new(
        &[],
        r#"{"question":"proceed without a leader?"}"#,
        "Proceeded.",
    );
    let application = question_host(directory.path(), fixture.clone());
    let job = application
        .start_run(
            "leaderless".into(),
            r#"export default async function main() {
                    return await ask("gate", { questions: true, route: [{ model: "gpt-6.1-terra", harness: "codex" }] });
                }"#
            .into(),
            Value::Null,
        )
        .unwrap();
    let run_id = job.id.clone();
    wait_until(&application, || {
        application
            .jobs
            .get(&run_id)
            .ok()
            .flatten()
            .and_then(|job| job.result)
            .map(|result| {
                result["dispatch"]["0:agent.ask"]["question"]["state"] == json!("human")
            })
            .unwrap_or(false)
    })
    .await;
    let answered = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Answer {
                instance_ref: None,
                run_id: run_id.clone(),
                question_id: "q1".into(),
                text: "yes".into(),
            }),
        )
        .await
        .unwrap();
    assert_ne!(answered.is_error, Some(true), "{answered:?}");
    let done = terminal_with_ticks(&application, &run_id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result.unwrap(), json!("Proceeded."));
}

#[tokio::test]
async fn two_questions_to_one_leader_are_serialized() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = QuestionFixture::new(
        &[r#"{"answer":"first"}"#, r#"{"answer":"second"}"#],
        r#"{"question":"need a decision"}"#,
        "Resolved.",
    );
    let application = question_host(directory.path(), fixture.clone());
    let job = application
        .start_run_with_limit(
            "serial".into(),
            r#"export default async function main() {
                    const tasks = [() => ask("inspect A"), () => ask("inspect B")];
                    return await Promise.all(tasks.map(task => task()));
                }"#
            .into(),
            Value::Null,
            None,
            Some(json!({"prompt": "you decide"})),
        )
        .unwrap();
    let done = terminal_with_ticks(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    let deliveries = deliveries(&fixture.requests());
    let first_ask = deliveries
        .iter()
        .position(|delivery| {
            delivery["request_key"]
                .as_str()
                .is_some_and(|key| key.contains(":q1") && key.starts_with("wf-leaderq:"))
        })
        .expect("first question never reached the leader");
    let first_answer = deliveries
        .iter()
        .position(|delivery| {
            delivery["request_key"]
                .as_str()
                .is_some_and(|key| key.contains(":q1") && key.starts_with("wf-answer:"))
        })
        .expect("first answer never reached the child");
    let second_ask = deliveries
        .iter()
        .position(|delivery| {
            delivery["request_key"]
                .as_str()
                .is_some_and(|key| key.contains(":q2") && key.starts_with("wf-leaderq:"))
        })
        .expect("second question never reached the leader");
    let second_answer = deliveries.iter().position(|delivery| delivery["request_key"].as_str().is_some_and(|key| key.contains(":q2") && key.starts_with("wf-answer:"))).expect("second answer never reached the child");
    assert!((first_ask < first_answer && first_answer < second_ask && second_ask < second_answer) || (second_ask < second_answer && second_answer < first_ask && first_ask < first_answer), "leader questions overlapped");
}

#[tokio::test]
async fn hand_out_question_goes_to_project_coordinator_and_resumes_the_same_structured_ask() {
    struct Mailbox(Mutex<Vec<Value>>);
    impl ApplicationPort for Mailbox {
        fn call<'a>(
            &'a self, _: &'a ConnectionIdentity, request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                match request {
                    catalog::Request::Coordination { name: "mailbox_post", arguments: args } => {
                        self.0.lock().unwrap().push(args);
                        Some(CallToolResult::structured(json!({"post":{"seq":19}})))
                    }
                    catalog::Request::Coordination { name: "mailbox_read", arguments: args } => {
                        assert_eq!(args["topic"], "agent-herder");
                        assert_eq!(args["cursor"], 19);
                        Some(CallToolResult::structured(json!({
                            "roles":{"coordinator":{"holder":"claude"}},
                            "posts":[{"from":"claude", "replyTo":19, "text":"blue"}],
                            "cursor":20,
                        })))
                    }
                    _ => None,
                }
            })
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let fixture = QuestionFixture::new(
        &[], r#"{"question":"red or blue?","options":["red","blue"]}"#, r#"{"color":"blue"}"#,
    );
    let application = question_host(directory.path(), fixture.clone());
    let mailbox = Arc::new(Mailbox(Mutex::new(Vec::new())));
    assert!(application.attach_reads(mailbox.clone()));
    let job = application.start_run(
        "coordinator-question".into(),
        r#"export default async function main() {
            return await ask("pick a color", {
                coordinatorTopic: "agent-herder",
                route: [{ model: "gpt-6.1-terra", harness: "codex" }],
                schema: { type: "object", required: ["color"], properties: { color: { type: "string" } } },
            });
        }"#.into(),
        Value::Null,
    ).unwrap();

    let done = terminal_with_ticks(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result, Some(json!({"color":"blue"})));
    let letters = mailbox.0.lock().unwrap();
    assert_eq!(letters.len(), 1);
    assert_eq!(letters[0]["to"], json!(["coordinator"]));
    assert!(letters[0]["text"].as_str().unwrap().contains("red or blue?"));
    let turns = deliveries(&fixture.requests());
    assert_eq!(turns.len(), 2, "only the original ask and continuation");
    assert_eq!(turns[0]["session_ref"], turns[1]["session_ref"]);
    assert!(turns[1]["message"].as_str().unwrap().contains("Answer from the project coordinator: blue"));
    let metadata = done.metadata.unwrap();
    let questions: Vec<_> = metadata["events"].as_array().unwrap().iter()
        .filter(|event| event["kind"] == "question").collect();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0]["value"]["to"], "coordinator", "never queued for owner notification");
}
