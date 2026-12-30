use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};
fn runner(root: &Path) -> impl FnMut(&str, Value) -> Value + use<> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .env_clear()
        .env("HOME", root)
        .args([
            "--harness",
            "fast-agent",
            "--node",
            "local",
            "--instance",
            "fast-agent-local",
        ])
        .env("FAST_AGENT_HOME", root)
        .env("FAST_AGENT_BIN", root.join("fast-agent"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut rpc = move |method: &str, params: Value| {
        writeln!(
            child.stdin.as_mut().unwrap(),
            "{}",
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
        )
        .unwrap();
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert!(v.get("result").is_some(), "{v}");
        v["result"].clone()
    };
    let init = rpc(
        "initialize",
        json!({"harness":"fast-agent","ahapVersion":"0.1"}),
    );
    assert_eq!(init["capabilities"]["modelAtCreate"], true);
    rpc("init", json!({}));
    rpc
}

fn turn_after_retry(prompt: &str) -> (Value, Value) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cli = root.join("fast-agent");
    fs::write(
        &cli,
        r#"#!/usr/bin/python3
import json,pathlib,sys
def arg(name): return sys.argv[sys.argv.index(name)+1]
raw=json.loads(pathlib.Path(arg('--prompt-file')).read_text())['messages'][0]['content']['text']
prompt=raw.splitlines()[-1]
print('▲ Provider Error: 429 Too Many Requests',file=sys.stderr)
print('⟳ Retrying in 2s... (Attempt 1/3)',file=sys.stderr)
if prompt=='retry-crash': sys.exit('worker crashed')
assert prompt=='retry-ok',raw
sid='native-retry'
session=pathlib.Path(arg('--home'))/'sessions'/sid
session.mkdir(parents=True)
(session/'session.json').write_text(json.dumps(dict(session_id=sid)))
pathlib.Path(arg('--trajectory-output')).write_text(json.dumps(dict(session_id=sid,steps=[
    dict(source='user',message=prompt),
    dict(source='agent',message='I will check.'),
    dict(source='agent',message='The final answer.'),
    dict(source='system',message='Export complete.'),
])))
print('progress on stdout')
print('The final answer.')
"#,
    )
    .unwrap();
    fs::set_permissions(cli, fs::Permissions::from_mode(0o700)).unwrap();
    let mut rpc = runner(root);
    let id = rpc("createSession", json!({"options":{"cwd":root,"name":"retry"}}))["id"].clone();
    assert_eq!(
        rpc(
            "sendMessage",
            json!({"id":id,"options":{"inputId":"retry","message":prompt}}),
        )["ok"],
        true
    );
    let key = json!({"id":id});
    for _ in 0..500 {
        let row = rpc("getSession", key.clone());
        if row["status"] != "running" {
            return (row, rpc("getSessionMessages", key));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("FastAgent fixture did not finish");
}

#[test]
fn retry_then_crash_reports_the_terminal_error() {
    let (row, _) = turn_after_retry("retry-crash");
    assert_eq!(row["status"], "failed", "{row}");
    assert_eq!(row["failure"], "worker crashed", "{row}");
}

#[test]
fn retry_then_success_reports_only_the_final_trajectory_step() {
    let (row, messages) = turn_after_retry("retry-ok");
    assert_eq!(row["status"], "idle", "{row}");
    assert!(row["failure"].is_null(), "{row}");
    let answer = messages.as_array().unwrap().last().unwrap();
    assert_eq!(answer["role"], "assistant", "{messages}");
    assert_eq!(answer["text"], "The final answer.", "{messages}");
}

#[test]
fn durable_fast_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cli = root.join("fast-agent");
    fs::write(&cli,r#"#!/usr/bin/python3
import sys,json,pathlib,time,os,signal,hashlib,socket,datetime
args=sys.argv
def arg(k): return args[args.index(k)+1]
assert args[1]=='go' and '-x' in args and '--quiet' in args
home=pathlib.Path(arg('--home'))
assert pathlib.Path(arg('--workspace'))==home
p=pathlib.Path(arg('--prompt-file'))
assert p.stat().st_mode & 0o077 == 0
raw=json.loads(p.read_text())['messages'][0]['content']['text']
msg=raw.split('\n',1)[1] if raw.startswith('<!-- herder-fast-agent-turn:') else raw
with open('calls','a') as f: print(msg[:8],file=f)
def write_session(sid):
 d=home/'sessions'/sid;d.mkdir(parents=True,exist_ok=True)
 (d/'session.json').write_text(json.dumps(dict(session_id=sid,continuation=dict(cwd=str(home)),metadata=dict(last_user_prompt=raw))))
if msg in ('firstcut','latercut'):
 assert ('--resume' in args)==(msg=='latercut')
 if msg=='latercut': assert arg('--resume')=='native-one'
 if msg=='firstcut':
  sid='native-cut'
  d=home/'sessions'/sid;d.mkdir(parents=True)
  locks=d.parent/'.locks';locks.mkdir(exist_ok=True)
  key=sid+'-'+hashlib.sha256(sid.encode()).hexdigest()[:12]
  owner=dict(pid=os.getpid(),host=socket.gethostname(),surface='harness',
             started_at=datetime.datetime.now(datetime.timezone.utc).isoformat())
  (locks/(key+'.owner.json')).write_text(json.dumps(owner))
  (d/'session.json').write_text(json.dumps(dict(session_id=sid)))
 for _ in range(500):
  row=json.loads((p.parent/'session').read_text())
  if row.get('process') and (msg!='firstcut' or row.get('nativeId')=='native-cut'): break
  time.sleep(.01)
 else: sys.exit('missing process or early native session')
 parent=os.getppid();assert parent>1
 os.kill(parent,signal.SIGKILL)
 (home/msg).touch()
 for _ in range(500):
  if (home/(msg+'.exit')).exists(): break
  time.sleep(.01)
 sys.exit(1)
if msg.startswith('Your turn') and (home/'quota-gone').exists(): sys.exit('429 rate limit exceeded')
if msg.startswith('Your turn') and '--resume' not in args:
 assert 'precut' in msg and pathlib.Path.cwd()==home
 sid='native-fresh'
 write_session(sid)
elif msg=='precut':
 pathlib.Path('work-in-progress').write_text('preserved')
 for _ in range(500):
  if json.loads((p.parent/'session').read_text()).get('process'): break
  time.sleep(.01)
 os.kill(os.getpid(),signal.SIGTERM)
 sys.exit(1)
if msg in ('termcut','cutlimit'):
 if msg=='cutlimit': (home/'quota-gone').touch()
 for _ in range(500):
  if json.loads((p.parent/'session').read_text()).get('process'): break
  time.sleep(.01)
 os.kill(os.getpid(),signal.SIGTERM)
 if '--resume' not in args: sys.exit(1)
if msg in ('one','two'):
 assert '--resume' not in args
 sid='native-'+msg
 write_session(sid)
 while not (home/'release').exists(): time.sleep(.01)
elif msg.startswith('Your turn') and '--resume' not in args:
 assert pathlib.Path('work-in-progress').read_text()=='preserved'
else:
 sid=arg('--resume')
 assert sid in ('native-one','native-two','native-cut')
if msg.startswith('Your turn') and sid=='native-cut' and not (home/'first-recovery').exists():
 (home/'first-recovery').touch()
 sys.exit('first recovery failed')
if msg=='limit': sys.exit('429 rate limit exceeded')
if msg=='crash': sys.exit('api_key=sk-private\nworker crashed')
if msg=='empty': sys.exit(0)
if msg=='mismatch': sid='native-two'
if msg=='hold': time.sleep(30)
if msg.startswith('-'): assert msg=='-'+('x'*150000)+'\n---ASSISTANT'
d=home/'sessions'/sid;d.mkdir(parents=True,exist_ok=True)
(d/'session.json').write_text(json.dumps(dict(session_id=sid)))
t=pathlib.Path(arg('--trajectory-output'));assert not t.exists()
t.write_text(json.dumps(dict(session_id=sid,steps=[dict(source='user',message=msg),dict(source='agent',message='ok')],
    final_metrics=dict(total_prompt_tokens=10,total_cached_tokens=3,total_completion_tokens=2))))
print('ok')
"#).unwrap();
    fs::set_permissions(cli, fs::Permissions::from_mode(0o700)).unwrap();
    let mut rpc = runner(root);
    let create = json!({"options":{"cwd":root,"name":"test","model":"responses.gpt-6.3-astra?reasoning=low"}});
    let a = rpc("createSession", create.clone())["id"].clone();
    let b = rpc("createSession", create.clone())["id"].clone();
    assert_eq!(rpc("getSession", json!({"id":a}))["harness"], "fast-agent");
    let cut = rpc("createSession", create.clone())["id"].clone();
    let pre_session_cut = rpc("createSession", create)["id"].clone();
    let send = |id: &Value, msg: &str| json!({"id":id,"options":{"inputId":&msg[..msg.len().min(8)],"message":msg}});
    let receipt = rpc("sendMessage", send(&a, "one"));
    assert_eq!(receipt["ok"], true);
    assert_eq!(receipt["harness"], "fast-agent");
    assert_eq!(rpc("sendMessage", send(&b, "two"))["ok"], true);
    drop(rpc);
    let mut rpc = runner(root);
    assert_eq!(rpc("sendMessage", send(&a, "one")), receipt);
    fs::write(root.join("release"), "").unwrap();
    let long = format!("-{}\n---ASSISTANT", "x".repeat(150000));
    for (id, msg, status) in [
        (&a, "", "idle"),
        (&b, "", "idle"),
        (&b, "second", "idle"),
        (&cut, "firstcut", "idle"),
        (&a, "latercut", "idle"),
        (&pre_session_cut, "precut", "idle"),
        (&a, "termcut", "idle"),
        (&a, long.as_str(), "idle"),
        (&a, "limit", "failed"),
        (&a, "cutlimit", "failed"),
        (&a, "crash", "failed"),
        (&a, "empty", "failed"),
        (&a, "mismatch", "unknown"),
        (&a, "hold", "stopped"),
    ] {
        let key = json!({"id":id});
        if !msg.is_empty() {
            let receipt = rpc("sendMessage", send(id, msg));
            assert_eq!(receipt["ok"], true, "{receipt}");
        }
        if msg == "hold" {
            rpc("stopSession", key.clone());
        }
        if matches!(msg, "firstcut" | "latercut") {
            for _ in 0..500 {
                if root.join(msg).exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(root.join(msg).exists());
            drop(rpc);
            rpc = runner(root);
            assert_eq!(rpc("getSession", key.clone())["status"], "running");
            assert_eq!(rpc("sendMessage", send(id, msg))["ok"], true);
            fs::write(root.join(format!("{msg}.exit")), "").unwrap();
        }
        let mut row = Value::Null;
        for _ in 0..950 {
            row = rpc("getSession", key.clone());
            if row["status"] != "running" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(row["status"], status, "{row}");
        if msg == "firstcut" {
            let stored: Value = serde_json::from_slice(
                &fs::read(
                    root.join("herder-workers")
                        .join(id.as_str().unwrap())
                        .join("session"),
                )
                .unwrap(),
            )
            .unwrap();
            assert_eq!(stored["nativeId"], "native-cut");
            assert_eq!(stored["recoveryAttempts"], 2);
        }
        if msg == "mismatch" {
            assert_ne!(rpc("sendMessage", send(id, msg))["admitted"], true);
        }
        if matches!(msg, "limit" | "cutlimit") {
            assert!(row.to_string().contains("quota exhausted"));
        }
        if msg == "crash" {
            assert!(row.to_string().contains("worker crashed"));
            assert!(!row.to_string().contains("sk-private"));
        }
    }
    assert_eq!(
        fs::read_to_string(root.join("calls"))
            .unwrap()
            .lines()
            .filter(|s| *s == "one")
            .count(),
        1
    );
    let calls = fs::read_to_string(root.join("calls")).unwrap();
    for (prompt, count) in [
        ("firstcut", 1),
        ("latercut", 1),
        ("termcut", 1),
        ("precut", 1),
        ("Your tur", 6),
    ] {
        assert_eq!(
            calls.lines().filter(|line| *line == prompt).count(),
            count,
            "{calls}"
        );
    }
    let usage = fs::read_to_string(
        root.join("herder-workers")
            .join(a.as_str().unwrap())
            .join("usage.jsonl"),
    )
    .unwrap();
    assert!(usage.contains("\"cacheReadInputTokens\":3"));
}

#[test]
fn send_right_after_reported_end_is_admitted() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    std::os::unix::fs::symlink("/bin/true", root.join("fast-agent")).unwrap();
    let mut rpc = runner(root);
    let info = rpc(
        "createSession",
        json!({"options":{"cwd":root,"name":"test"}}),
    );
    let id = info["id"].as_str().unwrap();
    let key = json!({"id":id});
    let dir = root.join("herder-workers").join(id);

    // Reproduce the detached worker's last two effects independently of the
    // scheduler: persist its completed row, but retain its actual lock file.
    let lock_path = dir.join("lock");
    let guard = File::create_new(&lock_path).unwrap();
    guard.lock().unwrap();
    let turn = "00000000-0000-0000-0000-000000000001";
    let mut completed = info;
    completed["nativeLastTurn"] = json!({"turnId":turn,"status":"completed"});
    completed["event"] = json!("completed");
    let staged = dir.join("fixture-completion");
    fs::write(
        &staged,
        json!({"info":completed,"turn":turn,"messages":[]}).to_string(),
    )
    .unwrap();
    fs::rename(staged, dir.join("session")).unwrap();

    let draining = rpc("getSession", key.clone());
    let held = if draining["status"] == "running" {
        assert_eq!(
            draining["nativeLastTurn"]["status"], "running",
            "{draining}"
        );
        assert!(draining["event"].is_null(), "{draining}");
        drop(guard);
        assert_eq!(rpc("getSession", key), completed);
        None
    } else {
        // If the runner claims it is already idle, exercise the immediate
        // send with the barrier still held so the full refusal is reported.
        assert_eq!(draining["status"], "idle", "{draining}");
        Some(guard)
    };
    let receipt = rpc(
        "sendMessage",
        json!({"id":completed["id"],"options":{"message":"next","inputId":"next"}}),
    );
    assert_eq!(receipt["ok"], true, "status: {draining}; send: {receipt}");
    assert!(
        held.is_none(),
        "completion was reported under the lock: {draining}"
    );

    // Let the admitted worker exit before removing its private session folder.
    File::options()
        .write(true)
        .open(lock_path)
        .unwrap()
        .lock()
        .unwrap();
}
