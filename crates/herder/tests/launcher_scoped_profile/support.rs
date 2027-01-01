use super::*;

pub(super) struct Fixture {
    pub(super) root: PathBuf,
    pub(super) db: PathBuf,
    pub(super) gate: PathBuf,
    pub(super) profile: PathBuf,
    pub(super) config: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if std::env::var_os("HERDER_KEEP_OWNER_FIXTURE").is_some() {
            println!("OWNER_FIXTURE_PRESERVED {}", self.root.display());
        } else {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}

impl Fixture {
    pub(super) fn migrate_v4(&self) {
        let meta = fs::metadata(&self.gate).unwrap();
        let gate = acquire_pinned(&self.gate, meta.dev(), meta.ino()).unwrap();
        Writer::open_file(&self.db)
            .unwrap()
            .migrate_search_v4(&gate)
            .unwrap();
    }
    pub(super) fn new() -> Self {
        Self::new_in(&PathBuf::from(std::env::var_os("HOME").unwrap()))
    }
    pub(super) fn new_in(parent: &std::path::Path) -> Self {
        let root = parent.join(crate::fixture_root::unique("herder-launch"));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let db = root.join("state.db");
        let gate = root.join("gate");
        let profile = root.join("profile.json");
        let config = root.join("config.json");
        drop(Writer::create_file(&db).unwrap());
        let mut c = Connection::open(&db).unwrap();
        c.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(1),
        )
        .unwrap();
        let t = c.transaction().unwrap();
        t.execute_batch(include_str!("../../src/store/migration_v1_v2.sql"))
            .unwrap();
        t.commit().unwrap();
        let t = c.transaction().unwrap();
        t.execute_batch(include_str!("../../src/store/migration_v2_v3.sql"))
            .unwrap();
        t.commit().unwrap();
        drop(c);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&gate)
            .unwrap();
        let m = file.metadata().unwrap();
        let guard = acquire_pinned(&gate, m.dev(), m.ino()).unwrap();
        assert!(
            Writer::open_file(&db)
                .unwrap()
                .initialize_fresh_stop_authority(&guard, "generation", "test")
                .unwrap()
        );
        drop(guard);
        let f = Self {
            root,
            db,
            gate,
            profile,
            config,
        };
        f.write_profile("generation");
        fs::write(&f.config, r#"{"local_node_id":"local","nodes":[{"id":"local","endpoint":"local","authority":{"principal":"test","secret_ref":null},"instances":[]}]}"#).unwrap();
        f
    }
    pub(super) fn write_profile(&self, generation: &str) {
        let json = serde_json::json!({"database":self.db,"gate":self.gate,"generation":generation});
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true).mode(0o600);
        use std::io::Write;
        write!(options.open(&self.profile).unwrap(), "{json}").unwrap();
    }
    pub(super) fn launch(&self) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg("--config")
            .arg(&self.config)
            .arg("--scoped-profile")
            .arg(&self.profile)
            .stdin(Stdio::null())
            .output()
            .unwrap()
    }
}

pub(super) fn codex_fixture_profile(f: &Fixture, thread_id: &str) -> serde_json::Value {
    let fake = f.root.join("fake-codex");
    fs::write(&fake,r##"#!/usr/bin/python3
import json,os,sys
home=os.environ['CODEX_HOME']
defaults=os.path.join(home,'native-defaults.json')
def current():
 return json.load(open(defaults)) if os.path.exists(defaults) else {}
def update(values):
 settings=current(); settings.update(values)
 with open(defaults,'w') as out:json.dump(settings,out)
experimental=False
fresh=False
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r: continue
 m=r['method']; p=r.get('params',{})
 with open(os.path.join(home,'native-trace'),'a') as trace:trace.write(m+'\n')
 if m=='initialize':
  experimental=p.get('capabilities',{}).get('experimentalApi') is True
  v={'codexHome':os.path.realpath(home)}
 elif m=='model/list':
  v={'data':[{'model':'fixture','supportedReasoningEfforts':[{'reasoningEffort':e} for e in ['low','medium']]}],'nextCursor':None}
 elif m=='thread/settings/update':
  settings={'model':p.get('model','fixture'),'effort':p['effort'],'serviceTier':p['serviceTier']}
  update({'model':settings['model'],'reasoningEffort':settings['effort'],'serviceTier':settings['serviceTier']})
  print(json.dumps({'method':'thread/settings/updated','params':{'threadId':p['threadId'],'threadSettings':settings}}),flush=True)
  v={}
 elif m=='thread/start':
  if 'model_reasoning_effort' in p.get('config',{}):update({'reasoningEffort':p['config']['model_reasoning_effort']})
  fresh=True
  v={'thread':{'id':'fake-thread'}}
 elif m in ('thread/archive','thread/unarchive'):
  import sqlite3
  db=sqlite3.connect(os.path.join(home,'state_5.sqlite'))
  db.execute('CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY,archived INTEGER,cwd TEXT)')
  db.execute('INSERT OR REPLACE INTO threads VALUES(?,?,?)',(p['threadId'],int(m=='thread/archive'),home))
  db.commit();db.close()
  v={}
 elif m in ('thread/read','thread/resume'):
  if not fresh and not os.path.exists(os.path.join(home,'sent')):
   print(json.dumps({'id':r['id'],'error':{'code':-32000,'message':'thread not yet persisted for another process'}}),flush=True);continue
  if fresh and not os.path.exists(os.path.join(home,'sent')) and p.get('includeTurns') is True:
   print(json.dumps({'id':r['id'],'error':{'code':-32000,'message':'includeTurns unavailable before first message'}}),flush=True);continue
  turns=[{'id':'fake-turn','status':'completed','items':[{'type':'userMessage'}]}] if os.path.exists(os.path.join(home,'sent')) else []
  v={'thread':{'id':'fake-thread','status':{'type':'idle'},'path':os.path.join(home,'sessions','fixture.jsonl'),'cwd':home,'modelProvider':'fixture','model':'fixture','turns':turns,**current()},'modelProvider':'fixture'}
  if os.path.exists(os.path.join(home,'active-fixture')):
   v['thread']['status']={'type':'active'}
   v['thread']['turns']=[{'id':'active-turn','status':'inProgress'}] if p.get('includeTurns') else []
 elif m=='thread/loaded/list':v={'data':[],'nextCursor':None}
 elif m=='thread/turns/list':
  turns=[{'id':'fake-turn','status':'completed','items':[{'type':'userMessage'}]}] if os.path.exists(os.path.join(home,'sent')) else []
  if os.path.exists(os.path.join(home,'active-fixture')):turns=[{'id':'active-turn','status':'inProgress','items':[]}]
  for turn in turns:
   turn['itemsView']=p.get('itemsView','summary'); turn['items']=[] if turn['itemsView']=='notLoaded' else turn['items']
  v={'data':turns,'nextCursor':None}
 elif m=='turn/steer':
  assert p['threadId']=='fake-thread' and p['expectedTurnId']=='active-turn',p
  open(os.path.join(home,'steered'),'w').close()
  v={'turnId':'active-turn'}
 elif m=='turn/start':
  update({k:p[n] for k,n in [('reasoningEffort','effort'),('model','model'),('serviceTier','serviceTier')] if n in p})
  with open(os.path.join(home,'turn-efforts'),'a') as trace:trace.write(str(p.get('effort'))+'\n')
  open(os.path.join(home,'sent'),'w').write('1')
  v={'turn':{'id':'fake-turn'}}
 elif m=='thread/items/list' and not experimental:
  print(json.dumps({'id':r['id'],'error':{'code':-32601,'message':'experimentalApi required'}}),flush=True); continue
 elif m=='thread/items/list':
  if os.path.exists(os.path.join(home,'large-history')):
   offset=100 if p.get('cursor')=='native-page-2' else 0
   suffix='changed' if os.path.exists(os.path.join(home,'history-changed')) else 'stable'
   v={'data':[{'turnId':'fake-turn','item':{'id':f'item-{i}','type':'userMessage','content':[{'type':'text','text':f'{suffix}-{i}'}]}} for i in range(offset,min(offset+100,101))], 'nextCursor':'native-page-2' if offset==0 else None, 'backwardsCursor':None}
  else:v={'data':[{'turnId':'fake-turn','item':{'id':'fake-item','type':'userMessage','content':[{'type':'text','text':'unique test prompt'}]}}], 'nextCursor':None, 'backwardsCursor':None}
 else: raise Exception('unexpected '+m)
 print(json.dumps({'id':r['id'],'result':v}),flush=True)
"##.replace("fake-thread", thread_id)).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{"principal":"local-owner","node":"local","instance":"codex-test","executable":fake,"ahap_script":fake,"ahap_env":{"AHAP_CODEX_BIN":fake,"CODEX_HOME":f.root,"AHAP_CODEX_CWD":f.root,"AGENT_HERDER_WORKLOAD_ISOLATION":"off"},"code_home":f.root,"cwd":f.root}})
}

pub(super) fn recovery_client_meta() -> serde_json::Value {
    serde_json::json!({
        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":{},
        "io.modelcontextprotocol/clientInfo":{"name":"owner-recovery-fixture","version":"1"}
    })
}

pub(super) fn launch_recovery_owner(f: &Fixture) -> std::process::Child {
    launch_recovery_owner_with_config(f, None)
}

pub(super) fn launch_recovery_owner_with_config(
    f: &Fixture,
    config: Option<&std::path::Path>,
) -> std::process::Child {
    launch_owners(f, config, &[])
}

/// One process with the owner of `f` and those of `others`.
pub(super) fn launch_owners(
    f: &Fixture,
    config: Option<&std::path::Path>,
    others: &[&Fixture],
) -> std::process::Child {
    use std::io::{BufRead, BufReader, Write};
    let mut command = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"));
    if let Some(config) = config {
        command.env("HERDER_PROCESS_CONFIG", config);
    }
    for owner in std::iter::once(&f).chain(others) {
        command.arg("--trusted-owner-profile").arg(&owner.profile);
    }
    let mut child = command
        .env("HOME", &f.root)
        .env("AGENT_HERDER_CHANNEL_DIR", f.root.join("channels"))
        .env("HERDER_TEST_FAST_ARCHIVE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let input = child.stdin.as_mut().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    writeln!(
        input,
        "{}",
        serde_json::json!({"jsonrpc":"2.0","id":0,"method":"tools/list","params":{
            "_meta":recovery_client_meta()
        }})
    )
    .unwrap();
    input.flush().unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    if line.is_empty() {
        let mut errors = String::new();
        std::io::Read::read_to_string(child.stderr.as_mut().unwrap(), &mut errors).unwrap();
        panic!("owner exited before listing tools: {errors}");
    }
    let initialized: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert!(initialized["result"]["tools"].is_array(), "{initialized}");
    child.stdout = Some(output.into_inner());
    // Keep the owner from blocking when its diagnostic pipe fills during waits.
    let mut stderr = child.stderr.take().unwrap();
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(f.root.join("owner-stderr.log"))
        .unwrap();
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut stderr, &mut log);
    });
    child
}

pub(super) fn recovery_wait_status(
    child: &mut std::process::Child,
    harness: &str,
    target: &str,
) -> serde_json::Value {
    call_opencode_fixture(
        child,
        "automation_wait_status",
        serde_json::json!({
            "harness":harness,"native_session_id":target,"node_ref":"local"
        }),
    )
}

pub(super) fn check_unmapped_recovery_fences(child: &mut std::process::Child, harness: &str) {
    let missing = recovery_wait_status(child, harness, "ses_Missing");
    assert_eq!(missing["blocked"], false, "{missing}");
    for id in ["ses_Offline", "ses_WrongMiss"] {
        let status = recovery_wait_status(child, harness, id);
        assert_eq!(status["blocked"], true, "{status}");
        assert_eq!(status["complete"], false, "{status}");
        assert_eq!(
            status["reason"], "native_recovery_ownership_unavailable",
            "{status}"
        );
        assert!(status["recoveryOwner"].is_null());
    }
}

pub(super) struct FixtureChild(pub(super) std::process::Child);

impl Drop for FixtureChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub(super) fn opencode_fixture_rpc(
    owner: &mut std::process::Child,
    method: &str,
    mut params: serde_json::Value,
) -> serde_json::Value {
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader, Write};
    if params["_meta"].is_null() {
        params["_meta"] = recovery_client_meta();
    }
    if method == "tasks/get" {
        params["_meta"]["io.modelcontextprotocol/clientCapabilities"] =
            json!({"extensions":{"io.modelcontextprotocol/tasks":{}}});
    }
    let input = owner.stdin.as_mut().unwrap();
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
    )
    .unwrap();
    input.flush().unwrap();
    let mut line = String::new();
    BufReader::new(owner.stdout.as_mut().unwrap())
        .read_line(&mut line)
        .unwrap();
    let response: Value = serde_json::from_str(&line).unwrap();
    assert!(response["result"].is_object(), "{response}");
    response["result"].clone()
}

pub(super) fn fixture_retryable_scope_busy(
    name: &str,
    args: &serde_json::Value,
    content: &serde_json::Value,
) -> bool {
    if content["effect"] != "none" {
        return false;
    }
    let read = matches!(
        name,
        "wait_await"
            | "automation_get"
            | "automation_list"
            | "automation_wait_status"
            | "deliver_receipt"
    );
    let keyed_registration = matches!(name, "wait_register" | "session_register")
        && args["request_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty());
    ((read || keyed_registration)
        && matches!(
            content["code"].as_str(),
            Some("scope_unavailable" | "scope_busy")
        ))
        || (name == "session_register" && keyed_registration && content["code"] == "authority_busy")
        || (name == "automation_wait_status" && content["code"] == "legacy_migration_unavailable")
}

pub(super) fn call_opencode_fixture(
    owner: &mut std::process::Child,
    name: &str,
    args: serde_json::Value,
) -> serde_json::Value {
    use serde_json::json;
    use std::{
        thread,
        time::{Duration, Instant},
    };
    let flat_name = name;
    let flat_args = args;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    loop {
        let response = opencode_fixture_rpc(
            owner,
            "tools/call",
            json!({"name":flat_name,"arguments":flat_args.clone()}),
        );
        let content = &response["structuredContent"];
        assert!(content.is_object(), "{response}");
        // The background sweep can briefly hold the scope gate.
        if !fixture_retryable_scope_busy(flat_name, &flat_args, content)
            || Instant::now() >= deadline
        {
            return content.clone();
        }
        thread::sleep(Duration::from_millis(50));
    }
}

pub(super) fn start_opencode_fixture(
    f: &Fixture,
) -> (FixtureChild, FixtureChild, serde_json::Value) {
    start_opencode_fixture_with_id(f, "ses_Interrupted")
}

pub(super) fn start_opencode_fixture_with_id(
    f: &Fixture,
    native_session_id: &str,
) -> (FixtureChild, FixtureChild, serde_json::Value) {
    start_opencode_fixture_with_owners(f, native_session_id, &[])
}

pub(super) fn start_opencode_fixture_with_owners(
    f: &Fixture,
    native_session_id: &str,
    others: &[&Fixture],
) -> (FixtureChild, FixtureChild, serde_json::Value) {
    use std::io::{BufRead, BufReader};

    let mut server = FixtureChild(
        Command::new("/usr/bin/python3")
            .arg(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/tests/fixtures/opencode_recovery_listing.py"
            ))
            .env("HERDER_FAKE_SESSION_ID", native_session_id)
            .current_dir(&f.root)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut port = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut port)
        .unwrap();
    let (owner, session) = start_opencode_owner_with_others(f, native_session_id, port.trim().parse().unwrap(), others);
    (server, owner, session)
}

pub(super) fn write_opencode_profile(f: &Fixture, instance: &str, native_session_id: &str, port: u16) {
    fs::write(&f.profile, serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
        "principal":"owner","node":"local","instance":instance,"kind":"opencode",
        "executable":fs::canonicalize("/usr/bin/python3").unwrap(), "code_home":f.root, "cwd":f.root,
        "ahap_base_url":format!("http://127.0.0.1:{port}"),
        "ahap_env":{"AHAP_OPENCODE_PASSWORD":"fixture-only"},
        "caller_session":{"hostId":"local","harness":"opencode","nativeSessionId":native_session_id}
    }}).to_string()).unwrap();
}

/// The native OpenCode owner over a server that listens already.
pub(super) fn start_opencode_owner(
    f: &Fixture,
    native_session_id: &str,
    port: u16,
) -> (FixtureChild, serde_json::Value) {
    start_opencode_owner_with_others(f, native_session_id, port, &[])
}

fn start_opencode_owner_with_others(
    f: &Fixture,
    native_session_id: &str,
    port: u16,
    others: &[&Fixture],
) -> (FixtureChild, serde_json::Value) {
    use herder::{
        domain::address::NodeRef,
        ownership::manifest::{AuthorityRoute, StorageAuthority, StorageId, StorageMarker},
    };
    use serde_json::json;

    write_opencode_profile(f, "native-opencode", native_session_id, port);

    let resources = f.root.join("resources");
    fs::create_dir(&resources).unwrap();
    fs::set_permissions(&resources, fs::Permissions::from_mode(0o700)).unwrap();
    let authority = StorageAuthority {
        storage_id: StorageId("opencode-wake-fixture".into()),
        authority_node: NodeRef("local".into()),
        root: resources.clone(),
        schema: "v1".into(),
        route: AuthorityRoute::Local,
    };
    fs::write(
        resources.join("storage.json"),
        serde_json::to_vec(&StorageMarker {
            schema: authority.schema.clone(),
            storage_id: authority.storage_id.clone(),
        })
        .unwrap(),
    )
    .unwrap();
    fs::set_permissions(resources.join("storage.json"), fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&f.config, json!({"version":1,"node_ref":"local","resources":authority,
        "worker":env!("CARGO_BIN_EXE_herder_process_worker"),"execution_root":f.root.join("executions"),
        "administrators":["owner"]}).to_string()).unwrap();

    let mut owner = FixtureChild(launch_owners(f, Some(&f.config), others));
    let session = call_opencode_fixture(
        &mut owner.0,
        "session_register",
        json!({"instance_ref":"native-opencode",
        "native_session_id":native_session_id,"request_key":"register-fixture"}),
    );
    assert!(session["session_ref"].is_string(), "{session}");
    (owner, session["session_ref"].clone())
}

pub(super) fn stop_opencode_fixture_owner(mut owner: FixtureChild) {
    drop(owner.0.stdin.take());
    assert!(owner.0.wait().unwrap().success());
}
