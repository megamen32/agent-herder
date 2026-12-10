#![cfg(target_os = "linux")]

use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, OptionalExtension, functions::FunctionFlags};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::{BufRead, BufReader, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::{Duration, Instant},
};

const PARENT: &str = "chatgpt::parent-fixture";
const CHILD: &str = "chatgpt::draft%3Achild-fixture";

struct Fixture {
    root: tempfile::TempDir,
    db: PathBuf,
    profile: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::Builder::new()
            .prefix("herder-chatgpt-callback-")
            .tempdir()
            .unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        for name in ["tmp", "leases"] {
            fs::create_dir(root.path().join(name)).unwrap();
            fs::set_permissions(root.path().join(name), fs::Permissions::from_mode(0o700)).unwrap();
        }
        let db = root.path().join("state.db");
        let gate = root.path().join("gate");
        let profile = root.path().join("profile.json");
        drop(Writer::create_file(&db).unwrap());
        let connection = Connection::open(&db).unwrap();
        connection
            .create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
                |_| Ok(1),
            )
            .unwrap();
        connection
            .execute_batch(include_str!("../src/store/migration_v1_v2.sql"))
            .unwrap();
        connection
            .execute_batch(include_str!("../src/store/migration_v2_v3.sql"))
            .unwrap();
        drop(connection);
        let gate_file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&gate)
            .unwrap();
        let metadata = gate_file.metadata().unwrap();
        let guard = acquire_pinned(&gate, metadata.dev(), metadata.ino()).unwrap();
        assert!(
            Writer::open_file(&db)
                .unwrap()
                .initialize_fresh_stop_authority(&guard, "generation", "test")
                .unwrap()
        );
        drop(guard);

        let adapter = root.path().join("adapter.py");
        fs::write(
            &adapter,
            r##"import json,os,sys
harness=os.environ['AHAP_HARNESS']
home=os.environ['HOME']
parent='chatgpt::parent-fixture'
child='chatgpt::draft%3Achild-fixture'
parent_messages=[]
for line in sys.stdin:
 r=json.loads(line); m=r['method']; p=r.get('params',{})
 trace={'method':m,'id':p.get('id')}
 if m=='initialize':
  v={'harness':harness,'capabilities':{'methods':['init','createSession','sendMessage','getSession','getSessionMessages'],'deliveryModes':['queue'],'nativeProtocol':'direct-cdp'}}
 elif m=='init':v=None
 elif m=='createSession':v={'id':child,'harness':harness,'title':'callback fixture'}
 elif m=='getSession':
  assert p['id'] in (parent,child)
  v={'id':p['id'],'harness':harness,'status':'idle','cwd':home}
 elif m=='getSessionMessages':
  if p['id']==child:
   state=json.load(open(os.path.join(home,'messages.json')))
   trace['stage']=state['stage'];v=state['messages']
  else:
   assert p['id']==parent
   v=parent_messages
 elif m=='sendMessage':
  sid=p['id'];options=p['options'];key=options['inputId']
  assert sid in (parent,child)
  native='parent-callback-input' if sid==parent else 'current-input'
  if sid==parent:
   with open(os.path.join(home,'deliveries.jsonl'),'a') as f:f.write(json.dumps(p)+'\n')
   parent_messages.append({'id':native,'nativeMessageId':native,'sessionId':parent,'role':'user','text':options['message'],'inputId':key})
  v={'ok':True,'admitted':True,'nativeInputMessageId':native,'inputId':key,'sessionId':sid,'harness':harness}
 else:raise Exception(m)
 with open(os.path.join(home,'trace.jsonl'),'a') as f:f.write(json.dumps(trace)+'\n')
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"##,
        )
        .unwrap();
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            &profile,
            json!({
                "database":db, "gate":gate, "generation":"generation",
                "owner":{
                    "kind":"chatgpt", "principal":"owner", "node":"fixture-host",
                    "instance":"chatgpt-fixture",
                    "callback_message_prefix":"fixture callback: ",
                    "executable":fs::canonicalize("/usr/bin/python3").unwrap(),
                    "ahap_script":adapter, "code_home":root.path(), "cwd":root.path()
                }
            })
            .to_string(),
        )
        .unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
        Self { root, db, profile }
    }

    fn set_messages(&self, stage: &str, messages: &[Value]) {
        let next = self.root.path().join("messages.next");
        fs::write(
            &next,
            json!({"stage":stage,"messages":messages}).to_string(),
        )
        .unwrap();
        fs::rename(next, self.root.path().join("messages.json")).unwrap();
    }

    fn records(&self, name: &str) -> Vec<Value> {
        fs::read_to_string(self.root.path().join(name))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    fn wait_reads_without_callback(&self, stage: &str) {
        wait_until("native observation before any callback", || {
            self.records("trace.jsonl")
                .iter()
                .filter(|record| record["stage"] == stage)
                .count()
                >= 2
        });
        assert!(self.records("deliveries.jsonl").is_empty(), "{stage}");
        let count: i64 = Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM settings WHERE scope='completion-outbox-v1'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 0, "premature outbox admission at {stage}");
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if !thread::panicking() {
            return;
        }
        for name in ["owner.stderr", "trace.jsonl"] {
            let text = fs::read_to_string(self.root.path().join(name)).unwrap_or_default();
            let tail: Vec<_> = text.lines().rev().take(24).collect();
            eprintln!(
                "fixture {name}: {}",
                tail.into_iter().rev().collect::<Vec<_>>().join("\n")
            );
        }
        if let Ok(db) = Connection::open(&self.db)
            && let Ok(mut query) = db.prepare("SELECT scope,setting_key,value_json FROM settings WHERE scope LIKE '%completion%' OR setting_key='created_by'")
            && let Ok(rows) = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))
        {
            for row in rows.flatten() {
                eprintln!("fixture callback state: {row:?}");
            }
        }
    }
}

struct Owner {
    child: Child,
    input: ChildStdin,
    output: Receiver<Value>,
    stderr: PathBuf,
}

impl Owner {
    fn start(fixture: &Fixture) -> Self {
        let stderr = fixture.root.path().join("owner.stderr");
        let log = fs::File::create(&stderr).unwrap();
        let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg("--trusted-owner-profile")
            .arg(&fixture.profile)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", fixture.root.path().join("tmp"))
            .env("HERDER_LEASE_DIR", fixture.root.path().join("leases"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, output) = mpsc::channel();
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                let Ok(value) = serde_json::from_str(&line) else {
                    break;
                };
                if send.send(value).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input,
            output,
            stderr,
        }
    }

    fn call(&mut self, value: Value) -> Value {
        let id = value["id"].clone();
        writeln!(self.input, "{value}").unwrap();
        self.input.flush().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let response = self
                .output
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap_or_else(|error| {
                    panic!(
                        "owner response unavailable: {error}; {}",
                        fs::read_to_string(&self.stderr).unwrap_or_default()
                    )
                });
            if response["id"] == id {
                return response;
            }
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn wait_until(description: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(Instant::now() < deadline, "timed out: {description}");
        thread::sleep(Duration::from_millis(50));
    }
}

fn row(id: &str, role: &str, text: &str) -> Value {
    json!({"id":id,"nativeMessageId":id,"sessionId":CHILD,"role":role,"text":text})
}

fn final_answer(id: &str, text: &str) -> Value {
    let mut answer = row(id, "assistant", text);
    answer["phase"] = json!("final");
    answer["completionStatus"] = json!("finished_successfully");
    answer["endTurn"] = json!(true);
    answer
}

#[test]
fn chatgpt_notify_parent_waits_for_exact_final_text_and_keeps_sender_route() {
    let fixture = Fixture::new();
    let mut rows = vec![
        row("old-input", "user", "old question"),
        final_answer("old-answer", "stale answer must not be sent"),
        row("current-input", "user", "current question"),
    ];
    fixture.set_messages("latest-user", &rows);
    let mut owner = Owner::start(&fixture);
    let sender = json!({
        "hostId":"fixture-host", "harness":"chatgpt", "nativeSessionId":PARENT
    });
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},
        "io.modelcontextprotocol/clientInfo":{"name":"chatgpt-callback-fixture","version":"1"}
    });
    let created = owner.call(json!({
        "jsonrpc":"2.0","id":1,"method":"tools/call",
        "params":{"_meta":meta,"name":"session_create","arguments":{
            "instance_ref":"chatgpt-fixture","prompt":"current question",
            "request_key":"create-callback-child","on_complete":"notify_parent","sender":sender
        }}
    }));
    assert_eq!(created["result"]["resultType"], "task", "{created}");
    let task = created["result"]["taskId"].as_str().unwrap();
    let mut completed = Value::Null;
    wait_until("create receipt", || {
        completed = owner.call(json!({
            "jsonrpc":"2.0","id":2,"method":"tasks/get",
            "params":{"_meta":meta,"taskId":task}
        }));
        completed["result"]["status"] != "working"
    });
    assert_eq!(completed["result"]["status"], "completed", "{completed}");
    let result = &completed["result"]["result"]["structuredContent"];
    assert_eq!(result["prompt"]["outcome"], "confirmed", "{completed}");
    assert_eq!(result["callback"]["state"], "enrolled", "{completed}");
    assert_eq!(result["callback"]["transport"], "chatgpt");
    assert_eq!(result["callback"]["parent"], sender);
    let child_ref = result["create"]["session_ref"].as_str().unwrap();

    let db = Connection::open(&fixture.db).unwrap();
    let raw: String = db
        .query_row(
            "SELECT value_json FROM settings WHERE scope=json_array('attribution',?1) AND setting_key='created_by'",
            [child_ref],
            |row| row.get(0),
        )
        .unwrap();
    let attribution: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(attribution["created_by_session"], sender);
    assert_eq!(attribution["callback_disabled"], false);
    fixture.wait_reads_without_callback("latest-user");

    let mut commentary = row("commentary", "assistant", "commentary must not be sent");
    commentary["phase"] = json!("commentary");
    commentary["completionStatus"] = json!("in_progress");
    commentary["endTurn"] = json!(false);
    rows.push(commentary);
    fixture.set_messages("commentary", &rows);
    fixture.wait_reads_without_callback("commentary");

    rows.push(final_answer("current-answer", "PONG callback final answer"));
    fixture.set_messages("final", &rows);
    wait_until("parent delivery", || {
        !fixture.records("deliveries.jsonl").is_empty()
    });
    let deliveries = fixture.records("deliveries.jsonl");
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0]["id"], PARENT);
    let message = deliveries[0]["options"]["message"].as_str().unwrap();
    assert!(message.contains("PONG callback final answer"), "{message}");
    assert!(
        message.starts_with("fixture callback: [Herder]"),
        "{message}"
    );
    assert!(!message.contains("commentary must not be sent"));
    assert!(!message.contains("stale answer must not be sent"));
    assert!(message.contains(child_ref));

    let mut outbox = Value::Null;
    wait_until("durable callback receipt", || {
        let raw: Option<String> = db
            .query_row(
                "SELECT value_json FROM settings WHERE scope='completion-outbox-v1'",
                [],
                |row| row.get(0),
            )
            .optional()
            .unwrap();
        outbox = raw
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or(Value::Null);
        outbox["finished"] == true
    });
    assert_eq!(outbox["item"]["event_id"], "current-input");
    assert_eq!(outbox["item"]["request_key"], result["callback"]["key"]);
    assert_eq!(outbox["item"]["payload"]["parent_peer"], sender);
    assert_eq!(outbox["attempts"], 1);

    let observed_before = fixture
        .records("trace.jsonl")
        .iter()
        .filter(|record| record["stage"] == "final")
        .count();
    wait_until("later duplicate observation", || {
        fixture
            .records("trace.jsonl")
            .iter()
            .filter(|record| record["stage"] == "final")
            .count()
            > observed_before
    });
    assert_eq!(fixture.records("deliveries.jsonl").len(), 1);
    assert_eq!(
        fixture
            .records("trace.jsonl")
            .iter()
            .filter(|record| record["method"] == "createSession")
            .count(),
        1
    );
}
