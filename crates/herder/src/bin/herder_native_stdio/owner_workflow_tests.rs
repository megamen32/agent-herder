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
    if thread == 'disconnect':
        break
    result = {'codexHome': os.environ['CODEX_HOME']} if thread is None else {'thread': {'id': thread, 'status': {'type': status}}}
    response = json.dumps({'id': request['id'], 'result': result})
    if thread == 'slow' and status == 'active':
        timer = threading.Timer(25, print, args=(response,), kwargs={'flush': True})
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
    let result = reader.completion("slow");
    let elapsed = start.elapsed();
    eprintln!("slow completion returned {result:?} after {elapsed:.3?}");
    assert_eq!(result, Ok(None));
    assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
    for status in ["failed", "error", "systemError"] {
        assert_eq!(
            reader.completion(status),
            Err("Codex turn reported an error".into())
        );
    }
    assert_eq!(reader.completion("disconnect"), Ok(None));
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

#[tokio::test]
async fn workflow_completion_slow_read_allows_second_run_to_dispatch() {
    let home = tempfile::tempdir().unwrap();
    let reader = Arc::new(workflow_reader(home.path()));
    let database = home.path().join("owner.db");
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
            cwd: home.path().to_string_lossy().into_owned(),
            reads: Default::default(),
        },
    ));
    let jobs = JobRegistry::open(WorkflowApplication::workflow_jobs_path(&database)).unwrap();
    let first = jobs.start("workflow", "first", None).unwrap();
    let second = jobs.start("workflow", "second", None).unwrap();
    for job in [&first, &second] {
        jobs.update(&job.id, |record| {
            record.state = JobState::Waiting;
            record.result = Some(json!({
                "source": "async function main() { return await agent('codex','model').ask('hello'); }",
                "journal": {},
                "pending": [{"key":"0:agent.ask","kind":"agent.ask","args":{"harness":"codex","model":"model","prompt":"hello"}}],
                "dispatch": if job.id == first.id {
                    json!({"0:agent.ask":{"dispatched":true,"native_session_id":"slow"}})
                } else {
                    json!({})
                },
            }));
        }).unwrap();
    }

    let start = Instant::now();
    application.start_tick();
    loop {
        let second = jobs.get(&second.id).unwrap().unwrap();
        if second.result.as_ref().unwrap()["dispatch"]["0:agent.ask"]["dispatched"] == true {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{second:?}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let elapsed = start.elapsed();
    eprintln!("second run dispatched after {elapsed:.3?}");
    assert!(elapsed < Duration::from_secs(10), "{elapsed:?}");
    assert_eq!(
        jobs.get(&first.id).unwrap().unwrap().state,
        JobState::Waiting
    );

    fs::write(home.path().join("fail-slow"), "").unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let first = jobs.get(&first.id).unwrap().unwrap();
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
