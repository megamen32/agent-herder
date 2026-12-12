#![cfg(target_os = "linux")]

use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{ChildStderr, ChildStdin, Command, Stdio},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const PARENT: &str = "sess_parent_fixture";

struct Fixture {
    root: PathBuf,
    db: PathBuf,
    gate: PathBuf,
    profile: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = PathBuf::from(std::env::var_os("HOME").unwrap()).join(format!(
            "herder-zcode-callback-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let db = root.join("state.db");
        let gate = root.join("gate");
        let profile = root.join("profile.json");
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
        Self {
            root,
            db,
            gate,
            profile,
        }
    }

    fn write_profile(&self) {
        let adapter = self.root.join("adapter.py");
        fs::write(
            &adapter,
            r##"import json,os,sys,time
harness=os.environ['AHAP_HARNESS']
parent='sess_parent_fixture'
child='sess_child_fixture'
stamp=int(time.time()*1000)
messages={}
for line in sys.stdin:
 r=json.loads(line); m=r['method']; p=r.get('params',{})
 if m=='initialize':
  v={'harness':harness,'capabilities':{'methods':['init','createSession','sendMessage','getSession','getSessionMessages','getQueuedContinuationState'],'deliveryModes':['queue'],'nativeAutomaticContinuation':'cold-queue-subscription-v1'}}
 elif m=='init': v=None
 elif m=='createSession': v={'id':child,'harness':harness}
 elif m=='getQueuedContinuationState':
  sid=p['id']; v={'id':sid,'harness':harness,'status':'idle','meta':{'nativeLoaded':False,'nativeStateObserved':False,'nativeColdContinuation':{'contract':'cold-queue-subscription-v1','state':'cold_preparable','sessionId':sid,'fingerprint':'a'*64,'observedAtMs':stamp}}}
 elif m=='getSession':
  completed=os.path.exists(os.path.join(os.environ['HOME'],'child-completed'))
  v={'id':p['id'],'harness':harness,'status':'running' if p['id']==child and not completed else 'idle','cwd':os.environ['HOME']}
  if p['id']==child: v['meta']={'nativeLastTurn':{'turnId':'turn_fixture','status':'completed' if completed else 'running'}}
 elif m=='getSessionMessages': v=messages.get(p['id'],[])
 elif m=='sendMessage':
  options=p.get('options',{}); mid='msg_'+str(sum(map(len,messages.values())))
  if options.get('inputId','').startswith('callback:'): open(os.path.join(os.environ['HOME'],'callback-sent'),'a').write('1')
  messages.setdefault(p['id'],[]).append({'id':mid,'inputId':options.get('inputId'),'sessionId':p['id'],'role':'user','text':options['message']})
  v={'ok':True,'admitted':True,'nativeInputMessageId':mid,'inputId':options.get('inputId')}
 else: raise Exception(m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"##,
        )
        .unwrap();
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
        let profile = json!({
            "database": self.db,
            "gate": self.gate,
            "generation": "generation",
            "owner": {
                "kind": "zcode",
                "principal": "owner",
                "node": "node",
                "instance": "zcode-fixture",
                "executable": fs::canonicalize("/usr/bin/python3").unwrap(),
                "ahap_script": adapter,
                "ahap_env": {
                    "AHAP_ZCODE_TRANSPORT": "official-server",
                    "AHAP_ZCODE_CREATE_MODEL": "fixture/model"
                },
                "code_home": self.root,
                "cwd": self.root,
                "caller_session": {
                    "hostId": "node",
                    "harness": "zcode",
                    "nativeSessionId": PARENT
                }
            }
        });
        fs::write(&self.profile, profile.to_string()).unwrap();
        fs::set_permissions(&self.profile, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn call(
    input: &mut ChildStdin,
    output: &mut std::io::BufReader<std::process::ChildStdout>,
    stderr: &mut ChildStderr,
    value: Value,
) -> Value {
    use std::io::{BufRead, Read, Write};
    writeln!(input, "{value}").unwrap();
    input.flush().unwrap();
    let mut line = String::new();
    if output.read_line(&mut line).unwrap() == 0 {
        let mut diagnostic = String::new();
        stderr.read_to_string(&mut diagnostic).unwrap();
        panic!("owner exited before response: {diagnostic}");
    }
    serde_json::from_str(&line).unwrap()
}

fn parent_binding_count(db: &Path) -> i64 {
    Connection::open(db)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM session_bindings WHERE native_session_id=?1",
            [PARENT],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn zcode_parent_is_registered_for_callback_without_losing_attribution() {
    use std::io::BufReader;
    let fixture = Fixture::new();
    fixture.write_profile();
    let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
        .arg("--trusted-owner-profile")
        .arg(&fixture.profile)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut stderr = child.stderr.take().unwrap();
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},
        "io.modelcontextprotocol/clientInfo":{"name":"zcode-callback-test","version":"1"}
    });
    let create = call(
        &mut input,
        &mut output,
        &mut stderr,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":meta,"name":"session_create","arguments":{"instance_ref":"zcode-fixture","prompt":"child fixture","request_key":"create-child"}}}),
    );
    assert_eq!(create["result"]["resultType"], "task", "{create}");
    let task_id = create["result"]["taskId"].as_str().unwrap();
    let task_deadline = std::time::Instant::now() + Duration::from_secs(8);
    let completed = loop {
        let value = call(
            &mut input,
            &mut output,
            &mut stderr,
            json!({"jsonrpc":"2.0","id":2,"method":"tasks/get","params":{"_meta":meta,"taskId":task_id}}),
        );
        if value["result"]["status"] != "working" {
            break value;
        }
        assert!(
            std::time::Instant::now() < task_deadline,
            "create task did not finish"
        );
        thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(completed["result"]["status"], "completed", "{completed}");
    let child_ref = completed["result"]["result"]["structuredContent"]["create"]["session_ref"]
        .as_str()
        .unwrap()
        .to_owned();

    // Parent registration is lazy: a running child has no completion to route.
    assert_eq!(parent_binding_count(&fixture.db), 0);
    assert!(!fixture.root.join("callback-sent").exists());
    fs::write(fixture.root.join("child-completed"), "").unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    while (parent_binding_count(&fixture.db) == 0 || fs::read_to_string(fixture.root.join("callback-sent")).unwrap_or_default().is_empty())
        && std::time::Instant::now() < deadline
    {
        thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        parent_binding_count(&fixture.db),
        1,
        "ZCode parent was not registered"
    );
    assert_eq!(
        fs::read_to_string(fixture.root.join("callback-sent")).unwrap(),
        "1"
    );
    let connection = Connection::open(&fixture.db).unwrap();
    let raw: String = connection
        .query_row(
            "SELECT value_json FROM settings WHERE scope=json_array('attribution',?1) AND setting_key='created_by'",
            [&child_ref],
            |row| row.get(0),
        )
        .unwrap();
    let attribution: Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(attribution["created_by_session"]["nativeSessionId"], PARENT);
    drop(input);
    child.kill().unwrap();
    child.wait().unwrap();
}
