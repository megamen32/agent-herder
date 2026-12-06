use super::*;
use herder::application::automation_jobs::JobState;
use rmcp::model::CallToolResult;
use serde_json::json;
use std::time::Instant;

fn workflow_reader(home: &Path) -> CodexWorkflowReader {
    fs::write(
        home.join("app-server"),
        r#"
import json, os, pathlib, sys, threading
for line in sys.stdin:
    request = json.loads(line)
    if 'id' not in request:
        continue
    thread = request.get('params', {}).get('threadId')
    status = thread
    if thread == 'slow':
        status = 'failed' if pathlib.Path('fail-slow').exists() else 'active'
    if thread == 'slow':
        pathlib.Path('poll-started').touch()
    if thread == 'delayed':
        status = 'idle'
    if thread == 'disconnect':
        break
    result = {'codexHome': os.environ['CODEX_HOME']} if thread is None else {'thread': {'id': thread, 'status': {'type': status}}}
    if request['method'] == 'thread/items/list':
        result = {'data': [{'turnId': 'turn', 'item': {'id': 'answer', 'type': 'agentMessage', 'text': 'done'}}]}
    response = json.dumps({'id': request['id'], 'result': result})
    if (thread == 'slow' and status == 'active') or (thread == 'delayed' and request['method'] == 'thread/read'):
        timer = threading.Timer(25 if thread == 'slow' else 3, print, args=(response,), kwargs={'flush': True})
        timer.daemon = True
        timer.start()
    else:
        print(response, flush=True)
"#,
    )
    .unwrap();
    let instance = InstanceRef {
        node: NodeRef("fixture".into()),
        instance_id: "instance".into(),
    };
    let process = CodexInstance {
        instance_id: instance.instance_id.clone(),
        executable: "/usr/bin/python3".into(),
        code_home: home.into(),
        cwd: home.into(),
        socket_path: None,
    };
    let timeout = Duration::from_secs(20);
    let messages = Arc::new(Mutex::new(
        CodexReader::open(process.clone(), timeout).unwrap(),
    ));
    CodexWorkflowReader {
        control: Arc::new(Control {
            create: Arc::new(CodexCreateControl::open(process, instance, timeout).unwrap()),
            reader: messages.clone(),
            database: home.join("owner.db"),
        }),
        messages,
    }
}

#[test]
fn workflow_completion_defers_a_slow_read_but_reports_failed_status() {
    let home = tempfile::tempdir().unwrap();
    let reader = workflow_reader(home.path());
    let start = Instant::now();
    let result = reader.completion("slow", &mut None);
    let elapsed = start.elapsed();
    eprintln!("slow completion returned {result:?} after {elapsed:.3?}");
    assert_eq!(result, Ok(None));
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    for status in ["failed", "error", "systemError"] {
        assert_eq!(
            reader.completion(status, &mut None),
            Err("Codex turn reported an error".into())
        );
    }
}

struct ConfirmedDispatch;

impl ApplicationPort for ConfirmedDispatch {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, _: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async {
            Some(CallToolResult::structured(json!({
                "session_ref": "session:second",
                "address": {"native_session_id": "active"},
                "outcome": "confirmed"
            })))
        })
    }
}

fn workflow_application(home: &Path) -> (Arc<WorkflowApplication>, JobRegistry) {
    let reader = Arc::new(workflow_reader(home));
    let database = home.join("owner.db");
    let application = Arc::new(WorkflowApplication::open(&database).unwrap().with_host(
        WorkflowHost {
            identity: ConnectionIdentity::new(
                Caller::Principal(VerifiedPrincipal {
                    id: PrincipalId("owner".into()),
                }),
                None,
            ),
            create: Arc::new(ConfirmedDispatch),
            create_resolver: None,
            deliver: Arc::new(ConfirmedDispatch),
            mcp: None,
            callback: None,
            reader,
            instance_ref: "instance".into(),
            cwd: home.to_string_lossy().into_owned(),
            reads: Default::default(),
        },
    ));
    let jobs = JobRegistry::open(WorkflowApplication::workflow_jobs_path(&database)).unwrap();
    (application, jobs)
}

fn waiting_workflow(jobs: &JobRegistry, name: &str, thread: Option<&str>) -> String {
    let run = jobs.start("workflow", name, None).unwrap();
    jobs.update(&run.id, |record| {
        record.state = JobState::Waiting;
        record.result = Some(json!({
            "source": "async function main() { return await agent('codex','model').ask('hello'); }",
            "journal": {},
            "pending": [{"key":"0:agent.ask","kind":"agent.ask","args":{"harness":"codex","model":"model","prompt":"hello"}}],
            "dispatch": match thread {
                Some(thread) => json!({"0:agent.ask":{"dispatched":true,"native_session_id":thread}}),
                None => json!({}),
            },
        }));
    }).unwrap();
    run.id
}

#[tokio::test]
async fn workflow_completion_slow_read_allows_second_run_to_dispatch() {
    let home = tempfile::tempdir().unwrap();
    let (application, jobs) = workflow_application(home.path());
    let first = waiting_workflow(&jobs, "first", Some("slow"));
    let second = waiting_workflow(&jobs, "second", None);

    let start = Instant::now();
    application.start_tick();
    loop {
        let second = jobs.get(&second).unwrap().unwrap();
        if second.result.as_ref().unwrap()["dispatch"]["0:agent.ask"]["dispatched"] == true {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{second:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let elapsed = start.elapsed();
    eprintln!("second run dispatched after {elapsed:.3?}");
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
    assert_eq!(jobs.get(&first).unwrap().unwrap().state, JobState::Waiting);

    fs::write(home.path().join("fail-slow"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let first = jobs.get(&first).unwrap().unwrap();
        if first.state == JobState::Failed {
            assert!(
                first
                    .error
                    .unwrap()
                    .contains("Codex turn reported an error")
            );
            break;
        }
        assert!(Instant::now() < deadline, "{first:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn review_poll_closed_transport_fails_step() {
    let home = tempfile::tempdir().unwrap();
    let (application, jobs) = workflow_application(home.path());
    let run = waiting_workflow(&jobs, "closed", Some("disconnect"));
    let deadline = Instant::now() + Duration::from_secs(4);
    application.start_tick();
    loop {
        let job = jobs.get(&run).unwrap().unwrap();
        if job.state == JobState::Failed {
            let error = job.error.unwrap();
            eprintln!("closed transport -> failed: {error}");
            assert!(
                error.contains("Codex") && !error.contains("timeout"),
                "{error}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "closed transport left step {:?}",
            job.state
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn review_poll_three_second_reads_complete_within_ten_seconds() {
    let home = tempfile::tempdir().unwrap();
    let (application, jobs) = workflow_application(home.path());
    let run = waiting_workflow(&jobs, "delayed", Some("delayed"));
    let start = Instant::now();
    application.start_tick();
    loop {
        let job = jobs.get(&run).unwrap().unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "three-second reads left run {:?}",
            job.state
        );
        if job.state == JobState::Completed {
            eprintln!("three-second reads -> completed in {:.3?}", start.elapsed());
            break;
        }
        assert_eq!(job.state, JobState::Waiting, "{job:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[test]
fn review_poll_overlap_refuses_create_and_submit_before_send() {
    let home = tempfile::tempdir().unwrap();
    let reader = workflow_reader(home.path());
    std::thread::scope(|scope| {
        let poll = scope.spawn(|| reader.completion("slow", &mut None));
        let deadline = Instant::now() + Duration::from_secs(1);
        while !home.path().join("poll-started").exists() {
            assert!(
                Instant::now() < deadline,
                "fixture did not receive thread/read"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        let control = reader.control.create.native_control();
        assert!(matches!(
            control.start_thread(home.path().to_str().unwrap()),
            Err(SubmitError::DefinitelyNotSent { reason }) if reason.contains("busy")
        ));
        let plan = DispatchPlan {
            target: SessionAddress {
                instance: control.instance().clone(),
                native_session_id: "slow".into(),
            },
            mode: SendMode::Current,
            expected_turn: Some("turn".into()),
        };
        assert!(matches!(
            control.submit_bounded(plan, "fixture", &RequestKey("overlap".into())),
            Err(SubmitError::DefinitelyNotSent { reason }) if reason.contains("busy")
        ));
        assert_eq!(poll.join().unwrap(), Ok(None));
    });
}
