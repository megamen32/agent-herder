use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ask_waits_for_opencode_background_result_without_sending_a_correction() {
    check_opencode_reader(false, false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ask_observes_an_empty_final_opencode_answer_once() {
    check_opencode_reader(true, false, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn observes_a_native_question_without_answering_a_form() {
    check_opencode_reader(false, true, false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exact_parent_at_the_observation_boundary_survives_pagination() {
    check_opencode_reader(false, false, true).await;
}

async fn check_opencode_reader(empty: bool, question_fixture: bool, parent_fixture: bool) {
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

    let listener = crate::test_ports::loopback_listener_async();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let stage = Arc::new(AtomicUsize::new(0));
    let state = stage.clone();
    let writes = Arc::new(AtomicUsize::new(0));
    let sent = writes.clone();
    let server = tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut lines = BufReader::new(&mut socket).lines();
            let request = lines.next_line().await.unwrap().unwrap();
            let mut length = 0;
            while let Some(header) = lines.next_line().await.unwrap().filter(|s| !s.is_empty()) {
                if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
            }
            let mut given = vec![0; length];
            lines.get_mut().read_exact(&mut given).await.unwrap();
            if !request.starts_with("GET ") {
                sent.fetch_add(1, SeqCst);
            }
            let step = state.load(SeqCst);
            let mut status = "200 OK";
            let body = match request.split_whitespace().nth(1).unwrap() {
                "/openapi.json" => json!({"openapi":"3.1.0","paths":{"/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}}}),
                "/api/session/ses_fixture/form/form_fixture/reply" if request.starts_with("POST ") => {
                    let given: serde_json::Value = serde_json::from_slice(&given).unwrap();
                    // OpenCode settles a form once and refuses every later answer.
                    let first = sent.load(SeqCst) == 1 && given == json!({"answer":{"q0":"blue"}});
                    status = if first { "204 No Content" } else { "409 Conflict" };
                    json!({})
                }
                "/api/session/ses_fixture/form" => {
                    // Synthetic shape from OpenCode v2.6.7 question tool form.
                    let form = json!({"id":"form_fixture","sessionID":if step == 7 {"ses_other"} else {"ses_fixture"},
                        "title":"Questions","metadata":{"kind":if step == 6 {"signin"} else {"question"},
                        "tool":{"messageID":"msg_question","id":"tool_question"}},
                        "fields":[{"key":"q0","title":"Fixture","description":"Choose a display color",
                        "type":"string","options":[{"value":"blue","label":"blue","description":"Blue"}],"custom":true}]});
                    json!({"data":if step >= 5 {vec![form]} else {vec![]}})
                }
                "/api/experimental/job?sessionID=ses_fixture" if step == 1 || step >= 5 => json!({"data":[]}),
                "/api/experimental/job?sessionID=ses_fixture" if step != 4 => {
                    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as u64;
                    let started = if step == 3 { now - 61 * 60_000 } else { now };
                    json!({"data":[{"kind":"shell","id":"sh_test","sessionID":"ses_fixture","status":"running",
                        "time":{"started":started},"shellID":"sh_test","command":"bash wait.sh","persistent":step == 2}]})
                }
                path if path.starts_with("/api/session/ses_fixture/message") => {
                    let answer = |id: &str, time: u64, text: &str| json!({"id":id,"type":"assistant",
                        "time":{"created":time,"completed":time+1},"finish":"stop","content":[{"type":"text","text":text}]});
                    if step >= 8 {
                        let mut final_row = answer("msg_answer", 3, "answer for the named prompt");
                        match step {
                            8 | 12 => final_row["parentID"] = json!("msg_queued"),
                            9 => final_row["parentID"] = json!("msg_user"),
                            11 => {
                                final_row["parentID"] = json!("msg_queued");
                                final_row.as_object_mut().unwrap().remove("finish");
                                final_row["error"] = json!({"type":"fixture"});
                            }
                            _ => {}
                        }
                        if path.contains("cursor=older") {
                            let mut older = vec![json!({"id":"msg_user","type":"user","text":"First",
                                "time":{"created":1}})];
                            if step == 12 {
                                older.insert(0, json!({"id":"msg_queued","type":"user","text":"Second",
                                    "time":{"created":2}}));
                            }
                            json!({"data":older,"cursor":{"previous":null,"next":null}})
                        } else if step == 12 {
                            json!({"data":[final_row],"cursor":{"previous":null,"next":"older"}})
                        } else {
                            json!({"data":[final_row, {"id":"msg_queued","type":"user","text":"Second",
                                "time":{"created":2}}],"cursor":{"previous":null,"next":"older"}})
                        }
                    } else {
                        let mut rows = vec![answer("msg_plain", 2, "Waiting"),
                            json!({"id":"msg_user","type":"user","text":"Work","time":{"created":1}})];
                        if step >= 5 {
                            rows[0] = json!({"id":"msg_question","type":"assistant","parentID":"msg_user","time":{"created":2},
                                "content":[{"type":"tool","id":"tool_question","name":"question","state":{"status":"running"}}]});
                        }
                        if step == 1 {
                            rows.insert(0, json!({"id":"msg_result","type":"synthetic","text":"<background-result />","time":{"created":4}}));
                            rows.insert(0, answer("msg_final", 5, r#"{"ok":true}"#));
                        }
                        if empty {
                            rows[0]["content"] = json!([]);
                        }
                        json!({"data":rows})
                    }
                }
                _ => { status = "404 Not Found"; json!({}) }
            }.to_string();
            let response = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            let _ = socket.write_all(response.as_bytes()).await;
        }
    });
    let instance = InstanceRef { node: NodeRef("server-88".into()), instance_id: "opencode-88".into() };
    let profile = herder::config::Profile { runtime_cwd: "/".into(), worktree_root: "/".into(), endpoint: Some(endpoint), secret_ref: None };
    let connection = OpenCodeConnection::open_read_only(instance, &profile, None).await.unwrap();
    let reader = NativeReader {
        recovery: OpenCodeSessionControl::new(connection.clone()),
        reader: OpenCodeSessionReader::new(connection),
        index_owner: None,
    };
    let observe = |step| {
        stage.store(step, SeqCst);
        WorkflowCompletionReader::observe(&reader, "ses_fixture", Some("msg_user"), None)
    };
    if parent_fixture {
        for step in [8, 11] {
            let first = observe(step);
            assert!(!first.terminal_turn, "another input's explicit parent is not ours");
            assert!(first.last_assistant.is_none());
            assert!(first.outcome.unwrap().is_none());
        }
        stage.store(12, SeqCst);
        let second = WorkflowCompletionReader::observe(&reader, "ses_fixture", Some("msg_queued"), None);
        assert!(second.terminal_turn);
        let answer = second.outcome.unwrap().unwrap();
        assert_eq!(answer.message_id, "msg_answer");
        assert_eq!(answer.text, "answer for the named prompt");
        let seen = WorkflowCompletionReader::observe(
            &reader, "ses_fixture", Some("msg_queued"), Some("msg_answer"),
        );
        assert!(seen.outcome.unwrap().is_none());
        for step in [9, 10] {
            let first = observe(step);
            assert!(first.terminal_turn, "joined mail without conflicting parent still completes");
            assert_eq!(first.outcome.unwrap().unwrap().message_id, "msg_answer");
        }
        assert_eq!(writes.load(SeqCst), 0, "observation must never resend");
        server.abort();
        return;
    }
    if question_fixture {
        let question = observe(5);
        assert!(!question.terminal_turn, "native form waits inside the original turn");
        let observed = serde_json::to_value(question).unwrap();
        assert_eq!(observed["native_question"]["form_id"], "form_fixture");
        for step in [6, 7] {
            let other = serde_json::to_value(observe(step)).unwrap();
            assert!(other["native_question"].is_null(), "unmarked or other-session forms are not delegated");
        }
        assert_eq!(writes.load(SeqCst), 0, "observation must not reply or send");
        use herder::workflows::FormReply::{Answered, Closed};
        for reply in [Answered, Closed] {
            assert_eq!(reader.answer_form("ses_fixture", "form_fixture", "q0", "blue"), reply);
        }
        server.abort();
        return;
    }
    let pending = observe(0);
    assert!(!pending.terminal_turn, "a background job still owns the turn");
    assert!(pending.last_assistant.is_none() && pending.outcome.unwrap().is_none());
    if empty {
        let answer = observe(1).outcome.unwrap().unwrap();
        assert_eq!(answer.message_id, "msg_final");
        assert_eq!(answer.text, "");
        let seen = WorkflowCompletionReader::observe(
            &reader, "ses_fixture", Some("msg_user"), Some("msg_final"),
        );
        assert!(seen.outcome.unwrap().is_none());
    } else {
        for step in [2, 3, 4] {
            assert_eq!(observe(step).outcome.unwrap().unwrap().text, "Waiting");
        }
        assert_eq!(observe(1).outcome.unwrap().unwrap().text, r#"{"ok":true}"#);
    }
    assert_eq!(writes.load(SeqCst), 0);
    server.abort();
}
use herder::{adapters::opencode::read::OpenCodeMessage, workflows::WorkflowReadError};

fn message(
    id: &str,
    role: &str,
    text: &str,
    created: f64,
    phase: Option<&'static str>,
) -> OpenCodeMessage {
    OpenCodeMessage {
        id: id.into(),
        parent_id: None,
        input_message_ids: None,
        execution_turn_id: None,
        model: None,
        role: role.into(),
        text: text.into(),
        created,
        completed: None,
        partial: None,
        phase,
        running_tool: false,
        activity: created,
        error: None,
    }
}

#[test]
fn mail_during_ask_keeps_the_json_answer() {
    let rows: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/opencode-runner/mail_during_ask.json"
    )).unwrap();
    let page = OpenCodeSessionMessages {
        session_id: "ses_fixture".into(), previous: None, next: None,
        messages: rows.iter().rev().map(|row| {
            let mut item = message(row["id"].as_str().unwrap(), row["role"].as_str().unwrap(),
                row["text"].as_str().unwrap(), row["created"].as_f64().unwrap(),
                (row["phase"] == "stop").then_some("stop"));
            item.completed = row["completed"].as_f64();
            item.partial = row["partial"].as_bool();
            item
        }).collect(),
    };
    let result = opencode_observation(Ok(page), Some("msg_2b04b76ff001aukYKCLvsUAXLs"), None, false);
    let answer = result.outcome.unwrap().unwrap();
    assert_eq!(answer.message_id, "msg_2b0671d21001Lzh7eh5ucEoqAu");
    assert_eq!(answer.text, r#"{"outcome":"done"}"#);
}

#[test]
fn observes_only_the_finished_assistant_message_of_the_requested_turn() {
    let mut page = OpenCodeSessionMessages {
        session_id: "ses_fixture".into(),
        previous: None,
        next: None,
        messages: vec![
            message("user", "user", "Answer", 1.0, None),
            message("intermediate", "assistant", "I will check", 2.0, None),
        ],
    };
    let observe =
        |page: &OpenCodeSessionMessages| opencode_observation(Ok(page.clone()), Some("user"), None, false);
    let intermediate = observe(&page);
    assert!(!intermediate.terminal_turn);
    assert!(intermediate.last_assistant.is_none());

    page.messages
        .insert(0, message("final", "assistant", "PONG", 3.0, Some("stop")));
    let finished = observe(&page);
    assert!(finished.terminal_turn);
    assert_eq!(finished.last_assistant.as_deref(), Some("PONG"));
    assert_eq!(finished.outcome.unwrap().unwrap().message_id, "final");

    page.messages[2].running_tool = true;
    page.messages[2].activity = 4.0;
    let running = observe(&page);
    assert!(!running.terminal_turn);
    assert!(running.outcome.unwrap().is_none());
    assert_eq!(running.activity.as_deref(), Some("4"));

    assert!(!opencode_observation(Ok(page.clone()), Some("another_turn"), None, false).terminal_turn);

    page.messages[2].running_tool = false;
    let failed_message = &mut page.messages[0];
    failed_message.phase = None;
    failed_message.completed = Some(5.0);
    failed_message.error = Some(json!({"status":401,"message":"provider rejected the request"}));
    let failed = observe(&page);
    assert!(failed.terminal_turn);
    assert!(failed.outcome.is_err());
}

/// The prompt gets a row that ended with a provider error, then a letter and a good answer: the ask ends with the
/// error, not with the answer of the letter.
#[test]
fn an_errored_row_ends_the_ask_before_the_later_good_answer() {
    let mut errored = message("errored", "assistant", "", 2.0, None);
    errored.completed = Some(3.0);
    errored.error = Some(json!({"status":503,"message":"provider unavailable"}));
    let page = OpenCodeSessionMessages {
        session_id: "ses_fixture".into(), previous: None, next: None,
        messages: vec![
            message("prompt", "user", "Work", 1.0, None),
            errored,
            message("letter", "user", "Mail", 3.0, None),
            message("good", "assistant", "PONG", 4.0, Some("stop")),
        ],
    };
    let observation = opencode_observation(Ok(page), Some("prompt"), None, false);
    assert!(observation.terminal_turn);
    let error = observation.outcome.unwrap_err();
    assert!(error.contains("503"), "{error}");
    assert!(!error.contains("PONG"), "{error}");
}

#[test]
fn callback_turn_uses_the_enrolled_user_message_id() {
    let mut messages = vec![
        message("assistant", "assistant", "failed", 2.0, None),
        message("enrolled-user", "user", "work", 1.0, None),
        message("queued-user", "user", "next", 3.0, None),
        message("queued-tool", "assistant", "working", 4.0, None),
    ];
    messages[0].completed = Some(2.0);
    messages[0].error = Some(json!({
        "type": "unrecognized_provider",
        "message":"provider rejected the request"
    }));
    messages[0].parent_id = Some("enrolled-user".into());
    messages[3].parent_id = Some("queued-user".into());
    messages[3].running_tool = true;

    let turn = opencode_native_turn(&messages, false, Some("enrolled-user")).unwrap();
    assert_eq!(turn.turn_id, "enrolled-user");
    assert_eq!(
        turn.status,
        herder::application::scoped_stop::NativeTurnStatus::Failed
    );
    assert_eq!(turn.last_assistant.as_deref(), Some("failed"));
    assert_eq!(
        turn.failure.as_deref(),
        Some("FAILED (unrecognized_provider): provider rejected the request")
    );
}

#[test]
fn maps_read_failures_to_workflow_observations() {
    for (error, expected) in [
        (
            "OpenCode message history returned HTTP 404",
            WorkflowReadError::SessionMissing,
        ),
        ("transport timed out", WorkflowReadError::Timeout),
    ] {
        let observation = opencode_observation(Err(ReadError(error.into())), None, None, false);
        assert_eq!(observation.read_error, Some(expected));
        assert!(!observation.terminal_turn);
    }
}

#[test]
fn workflow_error_keeps_http_status_for_retry_classification() {
    let mut failed = message("failed", "assistant", "", 2.0, None);
    failed.completed = Some(2.0);
    failed.error = Some(json!({"type":"provider.internal","status":503}));
    let observation = opencode_observation(
        Ok(OpenCodeSessionMessages {
            session_id: "ses_fixture".into(),
            previous: None,
            next: None,
            messages: vec![message("user", "user", "work", 1.0, None), failed],
        }),
        Some("user"),
        None,
        false,
    );

    assert!(observation.outcome.unwrap_err().contains("503"));
}

#[test]
fn next_user_is_the_first_successor_in_unordered_history() {
    let messages = [
        message("later", "user", "", 3.0, None),
        message("old", "user", "", 1.0, None),
        message("answer", "assistant", "", 1.5, Some("stop")),
        message("next", "user", "", 2.0, None),
    ];
    for (baseline, expected) in [("old", Some("next")), ("next", Some("later")),
        ("later", None), ("missing", None)] {
        assert_eq!(next_opencode_user(&messages, baseline), expected);
    }
}
