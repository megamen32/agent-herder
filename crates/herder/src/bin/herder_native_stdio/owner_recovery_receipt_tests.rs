use super::*;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{fs, time::Instant};

struct ReceiptBarrier {
    listener: std::net::TcpListener,
}

impl ReceiptBarrier {
    fn new(home: &std::path::Path) -> Self {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        fs::write(
            home.join("barrier-port"),
            listener.local_addr().unwrap().port().to_string(),
        )
        .unwrap();
        Self { listener }
    }

    fn release_after_observation(&self, case: &str, cursor: Option<&str>) {
        use std::{
            io::{self, BufRead, BufReader, Write},
            os::fd::AsRawFd,
        };
        // This watchdog bounds fixture failure. The completed observation,
        // rather than elapsed fixture sleep, is what releases the held reply.
        let deadline = Instant::now() + Duration::from_secs(8);
        let mut peer = loop {
            match self.listener.accept() {
                Ok((peer, _)) => break peer,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => panic!("receipt barrier accept failed: {error}"),
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "{case}: fixture never reached the receipt barrier"
            );
            let mut fd = libc::pollfd {
                fd: self.listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe {
                libc::poll(
                    &mut fd,
                    1,
                    remaining.as_millis().clamp(1, i32::MAX as u128) as i32,
                )
            };
            if ready < 0 {
                let error = io::Error::last_os_error();
                assert_eq!(error.kind(), io::ErrorKind::Interrupted, "{error}");
            }
        };
        // Accepted sockets may inherit the listener's mode on Darwin.
        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
        peer.set_write_timeout(Some(Duration::from_secs(8)))
            .unwrap();
        let mut ready = String::new();
        BufReader::new(&peer).read_line(&mut ready).unwrap();
        let observed: Value = serde_json::from_str(&ready).unwrap();
        assert_eq!(observed["case"], case);
        assert_eq!(observed["method"], "thread/turns/list");
        assert_eq!(observed["cursor"], json!(cursor));
        if let Err(error) = peer.write_all(b"R") {
            // A timed-out reader may already have retired its own fixture
            // process. Closing that peer is also a completed cancellation.
            assert!(
                matches!(
                    error.kind(),
                    io::ErrorKind::BrokenPipe
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::NotConnected
                ),
                "{case}: releasing receipt barrier failed: {error}"
            );
        }
    }
}

#[tokio::test]
async fn admitted_receipt_reads_only_the_exact_turns_and_keeps_uncertainty() {
    for case in [
        "completed",
        "old-completed",
        "pending",
        "same",
        "followup",
        "missing",
        "duplicate",
        "wrong-key",
        "extra-user",
        "wrong-row",
        "wrong-thread",
        "unknown",
        "no-input",
        "wrong-root",
        "overlap",
        "quota",
        "generated",
        "same-input",
        "moving-head",
        "other-completed",
        "cursor-loop",
        "page-17",
        "item-page-17",
        "resume",
        "resume-changed",
        "stale",
        "unattributed",
        "deadline",
    ] {
        let home = tempfile::tempdir().unwrap();
        let barrier = ReceiptBarrier::new(home.path());
        let sessions = home.path().join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        fs::write(sessions.join("rollout-thread.jsonl"), json!({"type":"event_msg","payload":{
            "type":"task_started","turn_id":"manual","turn_attribution":{"turn_id":"manual","turn_trigger":"composer"}
        }}).to_string()).unwrap();
        Connection::open(home.path().join("thread_history_1.sqlite"))
            .unwrap()
            .execute_batch(
                "CREATE TABLE thread_turns(thread_id,turn_id,status,rollout_byte_offset);
             INSERT INTO thread_turns VALUES('thread','manual','failed',0);",
            )
            .unwrap();
        fs::write(home.path().join("app-server"), CODEX_FIXTURE).unwrap();
        let instance = InstanceRef {
            node: NodeRef("fixture".into()),
            instance_id: "instance".into(),
        };
        let process = CodexInstance {
            instance_id: instance.instance_id.clone(),
            executable: "/usr/bin/python3".into(),
            code_home: home.path().to_path_buf(),
            cwd: home.path().to_path_buf(),
            socket_path: None,
        };
        let timeout = Duration::from_secs(2);
        let owner = OwnerNativeReader {
            reopened: Arc::new(
                NativeReader::open(process.clone(), instance.clone(), timeout).unwrap(),
            ),
            control: Arc::new(Control {
                reader: Arc::new(Mutex::new(
                    CodexReader::open(process.clone(), timeout).unwrap(),
                )),
                create: Arc::new(
                    CodexCreateControl::open(process, instance.clone(), timeout).unwrap(),
                ),
                database: std::path::PathBuf::from(":memory:"),
                metadata_inventory_home: None,
            }),
        };
        let receipt = NativeReceipt {
            target: SessionAddress {
                instance,
                native_session_id: "thread".into(),
            },
            native_id: "receipt".into(),
        };
        fs::write(home.path().join("case"), case).unwrap();
        fs::write(home.path().join("calls"), "").unwrap();
        if case == "completed" {
            for wrong_node in [true, false] {
                let mut foreign = receipt.clone();
                if wrong_node {
                    foreign.target.instance.node = NodeRef("foreign-node".into());
                } else {
                    foreign.target.instance.instance_id = "foreign-instance".into();
                }
                assert!(
                    owner
                        .reconcile_admitted_recovery(&foreign, "key")
                        .await
                        .is_err()
                );
                assert_eq!(fs::read_to_string(home.path().join("calls")).unwrap(), "");
            }
        }
        let mut observed = owner.reconcile_admitted_recovery(&receipt, "key").await;
        if matches!(case, "resume" | "resume-changed" | "deadline") {
            assert!(
                matches!(observed, Err(_) | Ok(Observation::Unknown { .. })),
                "{case}: {observed:?}"
            );
            barrier.release_after_observation(
                case,
                if case == "deadline" {
                    None
                } else {
                    Some("history-12")
                },
            );
        }
        if matches!(case, "resume" | "resume-changed") {
            assert!(
                matches!(observed, Err(_) | Ok(Observation::Unknown { .. })),
                "{case}: {observed:?}"
            );
            fs::write(home.path().join("calls"), "").unwrap();
            observed = owner.reconcile_admitted_recovery(&receipt, "key").await;
        }
        let calls: Vec<Value> = fs::read_to_string(home.path().join("calls"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(
            calls
                .iter()
                .all(|c| c[0] != "thread/read" || c[1]["includeTurns"] == false),
            "{case}: full thread hydration requested: {calls:?}"
        );
        assert!(
            !home.path().join("forbidden").exists(),
            "{case}: unexpected transport request: {calls:?}"
        );
        assert!(
            calls
                .iter()
                .any(|c| c[0] == "thread/read" && c[1]["threadId"] == "thread")
        );
        assert!(
            calls.iter().all(|c| c[1]["cursor"] != "ancient"),
            "{case}: read past receipt"
        );
        assert!(
            calls
                .iter()
                .all(|c| c[1]["cursor"] != "large-tool-output-tail"),
            "{case}: read past user item"
        );
        if matches!(
            case,
            "same"
                | "pending"
                | "unknown"
                | "missing"
                | "duplicate"
                | "wrong-thread"
                | "wrong-root"
                | "overlap"
                | "quota"
                | "other-completed"
                | "cursor-loop"
                | "resume-changed"
                | "unattributed"
                | "deadline"
        ) {
            assert!(
                calls.iter().all(|c| c[0] != "thread/items/list"),
                "{case}: unnecessary items"
            );
        }
        let turns: Vec<_> = calls
            .iter()
            .filter(|c| c[0] == "thread/turns/list")
            .collect();
        if matches!(case, "completed" | "pending" | "same") {
            assert_eq!(turns.len(), 1, "{case}: read behind the latest receipt");
            assert_eq!(turns[0][1]["limit"], 1);
        }
        if matches!(case, "completed" | "old-completed") {
            let items: Vec<_> = calls
                .iter()
                .filter(|c| c[0] == "thread/items/list")
                .collect();
            assert_eq!(items.len(), 1);
            assert_eq!(
                items[0][1]["limit"], 1,
                "loading items beyond the first user input"
            );
        }
        if case == "page-17" {
            assert_eq!(turns.len(), 17, "the exact receipt is on page 17");
        }
        if case == "resume" {
            assert_eq!(turns[0][1]["cursor"], Value::Null);
            assert_eq!(
                turns[1][1]["cursor"], "history-12",
                "lost the last acknowledged cursor"
            );
        }
        if case == "resume-changed" {
            assert_eq!(turns.len(), 2);
            assert_eq!(turns[1][1]["cursor"], "changed-tail");
        }
        if case == "item-page-17" {
            assert_eq!(turns.len(), 1);
            assert_eq!(
                calls.iter().filter(|c| c[0] == "thread/items/list").count(),
                17
            );
        }
        if case == "stale" {
            let cursors: Vec<_> = turns.iter().map(|c| c[1]["cursor"].clone()).collect();
            assert_eq!(
                cursors,
                vec![
                    Value::Null,
                    json!("prior"),
                    Value::Null,
                    json!("prior"),
                    json!("older")
                ]
            );
        }
        match case {
            "completed" | "old-completed" | "followup" | "page-17" | "item-page-17" | "resume"
            | "stale" => assert_eq!(
                observed,
                Ok(Observation::Confirmed {
                    receipt: receipt.clone()
                }),
                "{case}"
            ),
            "pending" => assert_eq!(
                observed,
                Ok(Observation::Pending {
                    receipt: receipt.clone()
                })
            ),
            _ => assert!(
                matches!(observed, Err(_) | Ok(Observation::Unknown { .. })),
                "{case}: {observed:?}"
            ),
        }
    }
}

const CODEX_FIXTURE: &str = r#"import json, os, socket, sys
from pathlib import Path
home = Path(os.environ['CODEX_HOME'])
def hold_reply(case, params):
    with socket.create_connection(('127.0.0.1', int((home/'barrier-port').read_text())), timeout=8) as peer:
        peer.settimeout(None)
        peer.sendall((json.dumps(dict(case=case, method='thread/turns/list', cursor=params.get('cursor'))) + '\n').encode())
        if peer.recv(1) != b'R':
            raise RuntimeError('receipt test barrier cancelled')
def turn(id, status, at):
    return dict(id=id, rootTurnId=id, status=status, startedAt=at, completedAt=at+1,
                itemsView='notLoaded', items=[], error={'codexErrorInfo':{'responseTooManyFailedAttempts':{'httpStatusCode':429}}})
for line in sys.stdin:
    req = json.loads(line)
    if 'id' not in req: continue
    method, p = req['method'], req['params']
    if method == 'initialize':
        result = dict(codexHome=str(home))
    else:
        case = (home/'case').read_text()
        with (home/'calls').open('a') as calls: print(json.dumps([method, p]), file=calls)
        try:
            assert p['threadId'] == 'thread'
            if method == 'thread/read':
                assert p['includeTurns'] is False
                result = {'thread':{'id':'foreign' if case=='wrong-thread' else 'thread',
                                    'path':str(home/'sessions'/'rollout-thread.jsonl')}}
            elif method == 'thread/turns/list':
                if case=='workflow-rpc-error':
                    print(json.dumps(dict(id=req['id'],error=dict(code=503,message='fixture-secret'))),flush=True)
                    continue
                assert p['sortDirection']=='desc' and p['itemsView']=='notLoaded' and 0 < p['limit'] <= 100
                cursor = p.get('cursor')
                if case=='deadline': hold_reply(case, p)
                if cursor is None:
                    id, status = {'completed':('receipt','completed'), 'pending':('receipt','inProgress'),
                                  'same':('receipt','failed'), 'no-input':('receipt','completed'),
                                  'item-page-17':('receipt','completed'), 'unattributed':('no-trigger','failed'),
                                  'unknown':('receipt','unknown')}.get(case, ('manual','failed'))
                    if case=='moving-head' and (home/'head-seen').exists(): id='changed'
                    if case=='moving-head': (home/'head-seen').touch()
                    if case=='other-completed': status='completed'
                    result = dict(data=[turn(id,status,10)],nextCursor='prior')
                    if case in ('page-17','resume','resume-changed'):
                        result['nextCursor']='history-2'
                        if case=='resume-changed' and (home/'paused-resume-changed').exists():
                            result=dict(data=[turn('changed','completed',20)],nextCursor='changed-tail')
                    if case=='wrong-root': result['data'][0]['rootTurnId']='receipt'
                    if case=='quota': result['data'][0]['error']['codexErrorInfo']='usageLimitExceeded'
                elif cursor=='prior':
                    if case=='stale' and not (home/'stale-once').exists():
                        (home/'stale-once').write_text(str(os.getpid()))
                        print(json.dumps(dict(id=req['id'],error=dict(code=-32600,message='invalid paginated history lineage'))),flush=True)
                        continue
                    if case=='stale': assert (home/'stale-once').read_text()!=str(os.getpid())
                    assert case not in ('completed','pending','same')
                    result = dict(data=[turn('middle','completed',8)], nextCursor='older')
                    if case=='cursor-loop': result['nextCursor']='prior'
                elif cursor=='older':
                    id = 'absent' if case in ('missing','other-completed') else 'receipt'
                    status = 'completed' if case.startswith('workflow-history') or case in ('old-completed','wrong-row','deadline','stale') else 'failed'
                    result = dict(data=[turn(id,status,2)],nextCursor=None if id=='absent' else 'ancient')
                    if case=='duplicate': result['data'].append(turn(id,status,1))
                    if case=='overlap': result['data'][0]['completedAt']=11
                elif case=='resume-changed' and cursor=='changed-tail':
                    result=dict(data=[turn('different-receipt','completed',12)],nextCursor=None)
                elif case in ('page-17','resume','resume-changed') and cursor.startswith('history-'):
                    n = int(cursor.split('-')[1])
                    assert 2 <= n <= 17
                    pause=home/('paused-'+case)
                    if case.startswith('resume') and n==12 and not pause.exists():
                        pause.touch()
                        hold_reply(case, p)
                    if n == 17: result = dict(data=[turn('receipt','completed',1)],nextCursor='ancient')
                    else: result = dict(data=[turn('intermediate-'+str(n),'completed',1)],nextCursor='history-'+str(n+1))
                else: raise ValueError('read past exact receipt')
            elif method == 'thread/items/list':
                id = p['turnId']
                if case.startswith('workflow-history'):
                    assert id == 'receipt'
                    if case.endswith('stale') and not (home/'stale-once').exists():
                        (home/'stale-once').write_text(str(os.getpid()))
                        print(json.dumps(dict(id=req['id'],error=dict(code=-32600,message='invalid paginated history lineage'))),flush=True)
                        continue
                    if case.endswith('stale'): assert (home/'stale-once').read_text()!=str(os.getpid())
                    result = dict(data=[dict(turnId=id,item=dict(type='agentMessage', id='answer', phase='final_answer', text='Original answer'))])
                    print(json.dumps(dict(id=req['id'],result=result)),flush=True)
                    continue
                assert id in ('receipt','manual') and 0 < p['limit'] <= 100
                assert p['deferOutput'] == {'commandExecution':True,'mcpToolCall':True}
                cursor = p.get('cursor')
                item = dict(type='userMessage', id='input-'+id, clientId='key' if id=='receipt' else 'composer-input')
                if case=='wrong-key' and id=='receipt': item['clientId']='other'
                if case in ('completed','old-completed'): item['clientId']=None
                if case=='same-input' and id=='manual': item['id']='input-receipt'
                if case=='generated' and id=='manual': item['clientId']='codex-recovery:another'
                if case=='no-input': item['type']='agentMessage'
                if case=='item-page-17':
                    n=1 if cursor is None else int(cursor.removeprefix('items-'))
                    assert 1 <= n <= 17
                    if n < 17: item=dict(type='agentMessage',id='agent-'+str(n))
                    next_cursor='items-'+str(n+1) if n < 17 else 'large-tool-output-tail'
                elif cursor is None:
                    next_cursor = 'more-items' if case=='extra-user' and id=='receipt' else None
                else:
                    assert cursor=='more-items' and case=='extra-user'
                    item['id']='second-user'
                    next_cursor = None
                result = dict(data=[dict(turnId='other' if case=='wrong-row' else id,item=item)],nextCursor=next_cursor)
                if case=='old-completed': result['nextCursor']='large-tool-output-tail'
            else: raise ValueError('unexpected RPC')
        except Exception:
            with (home/'forbidden').open('a') as violations: print(case, method, file=violations)
            print(json.dumps(dict(id=req['id'],error=dict(code=-32602,message='forbidden fixture request'))),flush=True)
            continue
    print(json.dumps(dict(id=req['id'],result=result)),flush=True)
"#;

#[test]
fn workflow_reader_sanitizes_remote_rpc_errors() {
    let home = tempfile::tempdir().unwrap();
    fs::write(home.path().join("app-server"), CODEX_FIXTURE).unwrap();
    fs::write(home.path().join("case"), "workflow-rpc-error").unwrap();
    let process = CodexInstance {
        instance_id: "workflow-fixture".into(),
        executable: "/usr/bin/python3".into(),
        code_home: home.path().to_path_buf(),
        cwd: home.path().to_path_buf(),
        socket_path: None,
    };
    let reader = CodexWorkflowReader {
        control: None,
        messages: Arc::new(Mutex::new(
            CodexReader::open(process, Duration::from_secs(2)).unwrap(),
        )),
    };
    let observed = reader.observe("thread", Some("original-turn"), None);
    let status = serde_json::to_value(observed).unwrap();
    assert_eq!(status["read_error"], "service_unavailable");
    assert!(!status.to_string().contains("fixture-secret"));
    assert_eq!(
        reader.completion("thread", None).unwrap_err(),
        "Codex read service unavailable"
    );
}

fn workflow_history_read(
    case: &str,
) -> (herder::workflows::AskObservation, Vec<serde_json::Value>) {
    let home = tempfile::tempdir().unwrap();
    fs::write(home.path().join("app-server"), CODEX_FIXTURE).unwrap();
    fs::write(home.path().join("case"), case).unwrap();
    let reader = CodexWorkflowReader {
        control: None,
        messages: Arc::new(Mutex::new(
            CodexReader::open(
                CodexInstance {
                    instance_id: "workflow-fixture".into(),
                    executable: "/usr/bin/python3".into(),
                    code_home: home.path().to_owned(),
                    cwd: home.path().to_owned(),
                    socket_path: None,
                },
                Duration::from_secs(2),
            )
            .unwrap(),
        )),
    };
    let result = reader.observe("thread", Some("receipt"), None);
    let calls = fs::read_to_string(home.path().join("calls"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    (result, calls)
}

#[test]
fn workflow_reader_finds_the_receipt_turn_behind_newer_turns() {
    let (result, calls) = workflow_history_read("workflow-history");
    assert_eq!(result.outcome.unwrap().unwrap().text, "Original answer");
    assert_eq!(calls.last().unwrap()[1]["turnId"], "receipt");
}

#[test]
fn workflow_reader_reopens_after_stale_item_lineage() {
    let (result, calls) = workflow_history_read("workflow-history-stale");
    assert_eq!(result.outcome.unwrap().unwrap().text, "Original answer");
    let methods: Vec<_> = calls.iter().map(|call| call[0].as_str().unwrap()).collect();
    assert_eq!(
        methods,
        [
            "thread/turns/list",
            "thread/turns/list",
            "thread/turns/list",
            "thread/items/list"
        ]
        .repeat(2)
    );
}
