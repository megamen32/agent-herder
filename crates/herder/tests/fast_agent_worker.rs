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
    runner_with_idle_limit(root, 3600)
}

fn runner_with_idle_limit(root: &Path, seconds: u64) -> impl FnMut(&str, Value) -> Value + use<> {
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
        .env(
            "HERDER_DURABLE_WORKER_IDLE_TIMEOUT_SECS",
            seconds.to_string(),
        )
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
    assert_eq!(init["capabilities"]["cancelByInput"], true);
    rpc("init", json!({}));
    rpc
}

#[test]
fn durable_fast_agent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let cli = root.join("fast-agent");
    fs::write(&cli,r#"#!/usr/bin/python3
import sys,json,pathlib,time,os,signal
args=sys.argv
def arg(k): return args[args.index(k)+1]
assert args[1]=='go' and '-x' in args and '--quiet' in args
home=pathlib.Path(arg('--home'))
assert pathlib.Path(arg('--workspace'))==home
p=pathlib.Path(arg('--prompt-file'))
assert p.stat().st_mode & 0o077 == 0
msg=json.loads(p.read_text())['messages'][0]['content']['text']
with open('calls','a') as f: print(msg[:8],file=f)
if msg in ('firstcut','latercut'):
 assert ('--resume' in args)==(msg=='latercut')
 if msg=='latercut': assert arg('--resume')=='native-one'
 for _ in range(500):
  if json.loads((p.parent/'session').read_text()).get('process'): break
  time.sleep(.01)
 else: sys.exit('missing process')
 parent=os.getppid();assert parent>1
 os.kill(parent,signal.SIGKILL)
 (home/msg).touch()
 for _ in range(500):
  if (home/(msg+'.exit')).exists(): break
  time.sleep(.01)
 sys.exit(1)
if msg.startswith('Your turn') and (home/'quota-gone').exists(): sys.exit('429 rate limit exceeded')
if msg in ('termcut','cutlimit'):
 if msg=='cutlimit': (home/'quota-gone').touch()
 for _ in range(500):
  if json.loads((p.parent/'session').read_text()).get('process'): break
  time.sleep(.01)
 os.kill(os.getpid(),signal.SIGTERM)
if msg in ('one','two'):
 assert '--resume' not in args
 sid='native-'+msg
 while not (home/'release').exists(): time.sleep(.01)
else:
 sid=arg('--resume')
 assert sid==('native-two' if msg=='second' else 'native-one')
if msg=='limit': sys.exit('429 rate limit exceeded')
if msg=='crash': sys.exit('api_key=sk-private\nworker crashed')
if msg=='empty': sys.exit(0)
if msg=='mismatch': sid='native-two'
if msg=='hold': time.sleep(30)
if msg.startswith('-'): assert msg=='-'+('x'*150000)+'\n---ASSISTANT'
d=home/'sessions'/sid;d.mkdir(parents=True,exist_ok=True)
(d/'session.json').write_text(json.dumps(dict(session_id=sid)))
t=pathlib.Path(arg('--trajectory-output'));assert not t.exists()
t.write_text(json.dumps(dict(session_id=sid,final_metrics=dict(total_prompt_tokens=10,total_cached_tokens=3,total_completion_tokens=2))))
print('ok')
"#).unwrap();
    fs::set_permissions(cli, fs::Permissions::from_mode(0o700)).unwrap();
    let mut rpc = runner(root);
    let create = json!({"options":{"cwd":root,"name":"test","model":"responses.gpt-6.3-astra?reasoning=low"}});
    let a = rpc("createSession", create.clone())["id"].clone();
    let b = rpc("createSession", create.clone())["id"].clone();
    assert_eq!(rpc("getSession", json!({"id":a}))["harness"], "fast-agent");
    let cut = rpc("createSession", create)["id"].clone();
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
        (&cut, "firstcut", "failed"),
        (&a, "latercut", "idle"),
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
        let mut sent = Value::Null;
        if !msg.is_empty() {
            sent = rpc("sendMessage", send(id, msg));
            assert_eq!(sent["ok"], true, "{sent}");
        }
        if msg == "hold" {
            // The stop herder itself sends: only the named input is cut.
            let mut cancel = |input: &Value| rpc("cancelTurn", json!({"id":id,"inputMessageId":input}));
            assert_eq!(cancel(&receipt["nativeInputMessageId"])["cancelled"], false);
            let input = &sent["nativeInputMessageId"];
            assert_eq!(cancel(input), json!({"sessionId":id,"inputMessageId":input,"cancelled":true}));
        }
        if matches!(msg, "firstcut" | "latercut") {
            for _ in 0..500 {
                if root.join(msg).exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            assert!(root.join(msg).exists());
            assert_eq!(rpc("getSession", key.clone())["status"], "running");
            fs::write(root.join(format!("{msg}.exit")), "").unwrap();
        }
        let mut row = Value::Null;
        for _ in 0..500 {
            row = rpc("getSession", key.clone());
            if row["status"] != "running" {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(row["status"], status, "{row}");
        if msg == "firstcut" {
            assert!(row["failure"].as_str().unwrap().contains("native session"));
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
        ("Your tur", 3),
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

#[test]
fn rare_turn_fails_when_fast_agent_hangs() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cli = root.join("fast-agent");
    // Finite backstop even on a broken build; the supervisor should kill it first.
    fs::write(
        &cli,
        "#!/bin/sh\necho started > calls\nexec /bin/sleep 20\n",
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let mut rpc = runner_with_idle_limit(root, 1);
    let created = rpc(
        "createSession",
        json!({"options":{"cwd":root,"name":"hang"}}),
    );
    let receipt = rpc(
        "sendMessage",
        json!({"id":created["id"],"options":{"message":"hang","inputId":"hang"}}),
    );
    assert_eq!(receipt["ok"], true);
    let key = json!({"id":created["id"]});
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let row = loop {
        let row = rpc("getSession", key.clone());
        if row["status"] != "running" || std::time::Instant::now() >= deadline {
            break row;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    // Do not leave a hanging fixture behind in the red run.
    if row["status"] == "running" {
        rpc("stopSession", key);
        File::options()
            .write(true)
            .open(
                root.join("herder-workers")
                    .join(created["id"].as_str().unwrap())
                    .join("lock"),
            )
            .unwrap()
            .lock()
            .unwrap();
    }
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "started\n");
    assert_eq!(row["status"], "failed", "{row}");
    assert_eq!(row["nativeLastTurn"]["status"], "failed");
    assert!(
        row["failure"].as_str().unwrap().contains("no CLI activity"),
        "{row}"
    );
}

#[test]
fn rare_turn_counts_silent_fast_agent_session_writes() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let cli = root.join("fast-agent");
    fs::write(
        &cli,
        r#"#!/usr/bin/python3
import datetime, hashlib, json, os, pathlib, socket, sys, time
args = sys.argv
def arg(key): return args[args.index(key)+1]
home = pathlib.Path(arg('--home'))
sid = 'native-active'
sessions = home/'sessions'
data = sessions/sid
data.mkdir(parents=True)
locks = sessions/'.locks'
locks.mkdir()
now = datetime.datetime.now(datetime.timezone.utc).isoformat()
digest = hashlib.sha256(sid.encode()).hexdigest()[:12]
(locks/f'{sid}-{digest}.owner.json').write_text(json.dumps(dict(
    pid=os.getpid(), host=socket.gethostname(), started_at=now, surface='harness')))
(data/'session.json').write_text(json.dumps(dict(session_id=sid)))
for index in range(16):
    (data/'history_agent.json').write_text(json.dumps([index]))
    time.sleep(.2)
pathlib.Path(arg('--trajectory-output')).write_text(json.dumps(dict(session_id=sid)))
print('finished after session writes')
"#,
    )
    .unwrap();
    fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
    let mut rpc = runner_with_idle_limit(root, 2);
    let created = rpc(
        "createSession",
        json!({"options":{"cwd":root,"name":"active"}}),
    );
    let receipt = rpc(
        "sendMessage",
        json!({"id":created["id"],"options":{"message":"active","inputId":"active"}}),
    );
    assert_eq!(receipt["ok"], true);
    let key = json!({"id":created["id"]});
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    let row = loop {
        let row = rpc("getSession", key.clone());
        if row["status"] != "running" || std::time::Instant::now() >= deadline {
            break row;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(row["status"], "idle", "{row}");
    assert_eq!(row["nativeLastTurn"]["status"], "completed", "{row}");
    assert_eq!(
        fs::read_to_string(root.join("sessions/native-active/history_agent.json")).unwrap(),
        "[15]"
    );
}
