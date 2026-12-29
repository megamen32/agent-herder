use super::*;

const KEY: &str = "0:agent.ask";

/// A child on another instance that works in silence and, like a local Claude session, knows no turn cursor.
struct SilentChild(Mutex<Vec<bool>>);

impl ApplicationPort for SilentChild {
    fn call<'a>(&'a self, _identity: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        let answer = match request {
            catalog::Request::Session(catalog::Session::Messages { cursor, .. }) => {
                self.0.lock().unwrap().push(cursor.is_some());
                if cursor.is_some() { json!({"code": "unsupported_cursor"}) } else { json!({"messages": []}) }
            }
            _ => json!({"status": "running"}),
        };
        Box::pin(async move { Some(CallToolResult::structured(answer)) })
    }
}

/// Server-100, 29.12: 8 of 10 writes of the 2.4 MB job file held nothing but the time of the next poll.
#[tokio::test]
async fn polls_of_a_silent_remote_child_do_not_rewrite_the_job_file() {
    let directory = tempfile::tempdir().unwrap();
    let application = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
    let child = Arc::new(SilentChild(Mutex::default()));
    let port: Arc<dyn ApplicationPort> = child.clone();
    let pending = json!({"key": KEY, "kind": "agent.ask", "args": {}, "issued_rev": 0});
    let job = application.jobs.start("workflow", "remote-poll-writes", None).unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(json!({"source": "", "journal": {}, "pending": [pending],
                "dispatch": {KEY: {"dispatched": true, "dispatched_at": unix_ms(), "session_ref": "child", "turn_id": "turn-1"}}}));
        })
        .unwrap();
    let saved = || application.jobs.get(&job.id).unwrap().unwrap().result.unwrap();
    let call: PendingCall = serde_json::from_value(pending.clone()).unwrap();
    let poll = async || {
        application.poll_remote_through(&port, &job.id, "", &Journal::default(), &call, &saved()["dispatch"][KEY]);
        while !application.inflight.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };

    poll().await;
    let first = saved();
    assert_eq!(*child.0.lock().unwrap(), [true, false], "the refused cursor is read again without it");

    poll().await;
    assert_eq!(child.0.lock().unwrap().len(), 2, "the pause holds the next poll back");

    for _ in 0..3 {
        application.end_remote_pauses();
        poll().await;
    }
    assert_eq!(child.0.lock().unwrap()[2..], [false, false, false], "a refused cursor is not tried again");
    assert_eq!(saved(), first, "a silent child changes nothing in the job file");
    assert!(first["dispatch"][KEY]["read_retry_at"].is_null(), "the time of the next poll is not saved");
}
