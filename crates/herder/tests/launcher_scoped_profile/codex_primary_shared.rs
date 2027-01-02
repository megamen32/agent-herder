use super::*;

#[test]
fn native_codex_primary_dispatches_resources_and_preserves_advisory_fail_open() {
    use herder::{
        domain::{
            address::{Authorization, NodeRef},
            resource::{ResourceDescriptor, ResourceKind, ResourceRef, ResourceScope},
        },
        ownership::{
            manifest::{AuthorityRoute, StorageAuthority, StorageId, StorageMarker},
            resource as registry,
        },
    };
    let native = Fixture::new();
    let secondary = Fixture::new();
    native.migrate_v4();
    secondary.migrate_v4();
    let fake = native.root.join("resource-fake-codex");
    fs::write(
        &fake,
        r#"#!/usr/bin/python3
import json,os,sys
home=os.environ['CODEX_HOME']
for line in sys.stdin:
 r=json.loads(line)
 if 'id' not in r:continue
 with open(os.path.join(home,'resource-native-trace'),'a') as trace:trace.write(r['method']+'\n')
 assert r['method']=='initialize',r['method']
 print(json.dumps({'id':r['id'],'result':{'codexHome':os.path.realpath(home)}}),flush=True)
"#,
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&native.profile, serde_json::json!({
        "database":native.db,"gate":native.gate,"generation":"generation","owner":{
            "kind":"codex","principal":"resource-owner","node":"local","instance":"native-primary",
            "executable":fake,"ahap_script":fake,
            "ahap_env":{"AHAP_CODEX_BIN":fake,"CODEX_HOME":native.root,"AHAP_CODEX_CWD":native.root,
                        "AGENT_HERDER_WORKLOAD_ISOLATION":"off"},
            "code_home":native.root,"cwd":native.root}
    }).to_string()).unwrap();
    let adapter = secondary.root.join("resource-fake-ahap.py");
    fs::write(&adapter, r#"import json,sys
for line in sys.stdin:
 r=json.loads(line);m=r['method']
 if m=='initialize':v={'harness':'chatgpt','capabilities':{'methods':['init','listSessions','getSession','getSessionMessages','createSession','sendMessage'],'deliveryModes':['queue']}}
 elif m=='init':v=None
 else:raise Exception('unexpected AHAP effect: '+m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#).unwrap();
    fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(&secondary.profile, serde_json::json!({
        "database":secondary.db,"gate":secondary.gate,"generation":"generation","owner":{
            "kind":"chatgpt","principal":"resource-owner","node":"local","instance":"ahap-secondary",
            "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":adapter,
            "code_home":secondary.root,"cwd":secondary.root}
    }).to_string()).unwrap();
    let resources = native.root.join("resources-store");
    fs::create_dir(&resources).unwrap();
    fs::set_permissions(&resources, fs::Permissions::from_mode(0o700)).unwrap();
    let authority = StorageAuthority {
        storage_id: StorageId("native-resource-fixture".into()),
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
    fs::set_permissions(
        resources.join("storage.json"),
        fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    // Match a provisioned installation before either native owner opens it.
    herder::application::delivery_keys::DeliveryKeyRegistry::new(authority.clone()).unwrap();
    let resource = ResourceRef("native-resource-slot".into());
    registry::register_or_update(
        &authority,
        ResourceDescriptor::new(
            resource.clone(),
            ResourceScope::Global,
            ResourceKind::Workspace,
            "fixture:native-resource".into(),
            authority.storage_id.0.clone(),
            None,
            0,
        ),
        Authorization::Authorized,
        None,
    )
    .unwrap();
    let (resource_dir, _) = authority
        .read_local_resource_marker(&resource, Authorization::Authorized)
        .unwrap();
    let config = native.root.join("process-runtime.json");
    fs::write(
        &config,
        serde_json::json!({
            "version":1,"node_ref":"local","worker":env!("CARGO_BIN_EXE_herder_process_worker"),
            "execution_root":native.root.join("executions"),"resources":authority,
            "administrators":["resource-owner"]
        })
        .to_string(),
    )
    .unwrap();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    let driver = native.root.join("probe-native-resources.py");
    fs::write(&driver, r#"import fcntl,json,os,select,signal,subprocess,sys,time
from pathlib import Path
binary,primary,secondary,config,resource_dir=sys.argv[1:]
config=Path(config);resource_dir=Path(resource_dir)
compat=os.environ.get('HERDER_V1_COMPAT_BINARY')
meta={'io.modelcontextprotocol/protocolVersion':'2026-07-28','io.modelcontextprotocol/clientCapabilities':{},'io.modelcontextprotocol/clientInfo':{'name':'native-resource-fixture','version':'1'},'principal':'other-admin'}
def exercise(mode):
 env=os.environ.copy();env['HERDER_NATIVE_COMMAND']=binary
 if mode=='missing':env.pop('HERDER_PROCESS_CONFIG',None)
 else:env['HERDER_PROCESS_CONFIG']=str(config)
 p=subprocess.Popen([compat or binary,'--trusted-owner-profile',primary,'--trusted-owner-profile',secondary],env=env,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=sys.stderr,start_new_session=True)
 pending=b'';seq=0
 def call(method,params,seconds=3):
  nonlocal pending,seq
  seq+=1
  params['_meta']={'principal':'other-admin'} if compat else meta
  p.stdin.write((json.dumps({'jsonrpc':'2.0','id':seq,'method':method,'params':params})+'\n').encode());p.stdin.flush()
  deadline=time.monotonic()+seconds
  while b'\n' not in pending:
   assert select.select([p.stdout],[],[],max(0,deadline-time.monotonic()))[0],'resource request blocked'
   data=os.read(p.stdout.fileno(),65536);assert data,'native owner exited before resource reply'
   pending+=data
  line,pending=pending.split(b'\n',1);reply=json.loads(line)
  assert reply['id']==seq,reply
  return reply
 def resource(args,seconds=3):
  args=dict(args);action=args.pop('action')
  name={'list':'resource_list','get':'resource_get','status':'resource_status','register':'resource_register','update':'resource_update','claim':'resource_claim','renew':'resource_renew','release':'resource_release','declare':'resource_declare','bind':'resource_bind','acquire':'resource_acquire','heartbeat':'resource_heartbeat','lease_release':'resource_lease_release','cancel':'resource_cancel'}[action]
  return call('tools/call',{'name':name,'arguments':args},seconds)['result']
 def value(reply):
  assert not reply.get('isError'),reply
  return reply['structuredContent']
 try:
  if compat:
   assert 'result' in call('initialize',{'protocolVersion':'2025-06-18','capabilities':{},'clientInfo':{'name':'native-resource-fixture','version':'1'}})
   p.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n');p.stdin.flush()
  listing=resource({'action':'list'})
  if mode=='missing':
   assert listing.get('isError') and listing['structuredContent']['code']=='resource_runtime_not_configured',listing
   return
  if mode=='denied':
   assert listing.get('isError'),listing
   return
  rows=value(listing)['resources'];assert len(rows)==1 and rows[0]['resource']['resource_ref']=='native-resource-slot',rows
  discovered=value(call('tools/call',{'name':'discover_instances','arguments':{}})['result'])
  assert {r['instance_ref'] for r in discovered['instances']}=={'native-primary','ahap-secondary'},discovered
  acquired=value(resource({'action':'claim','resource_ref':'native-resource-slot','purpose':'isolated wire fixture','request_key':'native-resource-claim','expires_at':'2099-01-01T00:00:00Z'}))
  assert acquired['status']=='acquired',acquired
  owner=(resource_dir/'owner.json').read_bytes()
  healthy=value(resource({'action':'get','resource_ref':'native-resource-slot'}))
  assert healthy['claim']['principal_ref']=='resource-owner',healthy
  declarations=resource_dir/'declarations.json';declarations.write_bytes(b'corrupt advisory fixture')
  degraded=value(resource({'action':'list'}))['resources'][0]
  assert degraded['claim']==healthy['claim'] and degraded['declarations_unavailable'] is True,degraded
  assert degraded['declarations']==[] and (resource_dir/'owner.json').read_bytes()==owner
  assert declarations.read_bytes()==b'corrupt advisory fixture'
  declarations.unlink()
  request={'action':'declare','resource_ref':'native-resource-slot','declaration':{'operation':'set','worktree':str(config.parent),'scope':'fixture','purpose':'advisory wire fixture','expires_at':'2099-01-01T00:00:00Z'}}
  with open(resource_dir/'declarations.lock','a+b') as lock:
   fcntl.flock(lock,fcntl.LOCK_EX)
   try:
    started=time.monotonic();busy=value(resource(request,1))
    assert time.monotonic()-started<1 and busy['status']=='unavailable' and busy['advisory'] is True,busy
    assert not declarations.exists() and (resource_dir/'owner.json').read_bytes()==owner
   finally:fcntl.flock(lock,fcntl.LOCK_UN)
  assert value(resource(request))['status']=='declared'
  assert (resource_dir/'owner.json').read_bytes()==owner
 finally:
  p.stdin.close()
  try:p.wait(timeout=2)
  except subprocess.TimeoutExpired:
   os.killpg(p.pid,signal.SIGKILL);p.wait(timeout=2)
exercise('ready')
preserved_owner=(resource_dir/'owner.json').read_bytes()
original=config.read_bytes();changed=json.loads(original);changed['administrators']=['other-admin']
try:
 config.write_text(json.dumps(changed))
 exercise('denied')
 assert (resource_dir/'owner.json').read_bytes()==preserved_owner
finally:config.write_bytes(original)
exercise('missing')
assert (resource_dir/'owner.json').read_bytes()==preserved_owner
"#).unwrap();
    let binary = std::env::var_os("HERDER_V1_CANDIDATE_BINARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_BIN_EXE_herder_native_stdio")));
    let result = Command::new("/usr/bin/python3")
        .arg(&driver)
        .arg(binary)
        .arg(&native.profile)
        .arg(&secondary.profile)
        .arg(&config)
        .arg(&resource_dir)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let trace = fs::read_to_string(native.root.join("resource-native-trace")).unwrap();
    assert!(trace.lines().count() >= 3);
    assert!(trace.lines().all(|line| line == "initialize"), "{trace}");
}

#[test]
fn shared_database_workflow_status_wait_and_cancel_across_owners() {
    use serde_json::json;

    let fixture = Fixture::new();
    let (_server, mut open_code, session_ref) = start_opencode_fixture(&fixture);
    let saved = call_opencode_fixture(
        &mut open_code.0,
        "workflow_save",
        json!({
            "instance_ref":"native-opencode", "name":"fixture", "source":"export default async function main() { return 'done'; }"
        }),
    );
    assert_eq!(saved["workflow"]["name"], "fixture", "{saved}");
    let standalone_run = call_opencode_fixture(
        &mut open_code.0,
        "workflow_run",
        json!({"instance_ref":"native-opencode", "name":"fixture", "args":{"instance":"native-opencode"}}),
    );
    let standalone_id = standalone_run["run_id"].as_str().unwrap();
    let ended = call_opencode_fixture(
        &mut open_code.0,
        "wait_await",
        json!({"target":{"kind":"workflow_run","run_id":standalone_id}, "timeout_ms":5000}),
    );
    assert_eq!(ended["run_state"], "completed", "{ended}");
    stop_opencode_fixture_owner(open_code);
    let codex_path = fixture.root.join("codex.json");
    let mut codex = codex_fixture_profile(&fixture, "workflow-fixture");
    codex["owner"]["principal"] = json!("owner");
    fs::write(&codex_path, codex.to_string()).unwrap();
    fs::set_permissions(&codex_path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut owner = FixtureChild(
        Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg("--trusted-owner-profile")
            .arg(&fixture.profile)
            .arg("--trusted-owner-profile")
            .arg(&codex_path)
            .env("HERDER_PROCESS_CONFIG", &fixture.config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    for (instance, other) in [
        ("codex-test", "native-opencode"),
        ("native-opencode", "codex-test"),
    ] {
        let run = if instance == "native-opencode" {
            standalone_run.clone()
        } else {
            call_opencode_fixture(
                &mut owner.0,
                "workflow_run",
                json!({"instance_ref":instance, "name":"fixture", "args":{"instance":instance}}),
            )
        };
        let id = run["run_id"].as_str().unwrap_or_else(|| panic!("{run}"));
        let foreign = call_opencode_fixture(
            &mut owner.0,
            "workflow_status",
            json!({
                "instance_ref":other, "run_id":id
            }),
        );
        assert_eq!(foreign["run"]["id"], id, "{foreign}");
        let reply = call_opencode_fixture(
            &mut owner.0,
            "wait_await",
            json!({
                "target":{"kind":"workflow_run","run_id":id}, "timeout_ms":"5000"
            }),
        );
        assert_eq!(reply["status"], "ended", "{reply}");
        assert_eq!(reply["run_id"], id);
        assert_eq!(reply["run_state"], "completed", "{reply}");
        if instance == "codex-test" {
            let armed = call_opencode_fixture(
                &mut owner.0,
                "wait_register",
                json!({"session_ref":session_ref, "request_key":"shared-workflow-wait",
                    "kind":{"kind":"workflow_run","run_id":id}, "wake_message":"workflow done"}),
            );
            assert_eq!(armed["status"], "armed", "{armed}");
        }
    }
    let saved = call_opencode_fixture(
        &mut owner.0,
        "workflow_save",
        json!({"instance_ref":"codex-test", "name":"pending", "source":
            "export default async function main() { await sleep(30000); }"}),
    );
    assert_eq!(saved["workflow"]["name"], "pending", "{saved}");
    let run = call_opencode_fixture(
        &mut owner.0,
        "workflow_run",
        json!({"instance_ref":"codex-test", "name":"pending", "args":{}}),
    );
    let id = run["run_id"].as_str().unwrap_or_else(|| panic!("{run}"));
    let cancel = call_opencode_fixture(
        &mut owner.0,
        "job_cancel",
        json!({"instance_ref":"native-opencode", "jobId":id}),
    );
    assert_eq!(cancel["job"]["id"], id, "{cancel}");
    assert!(
        matches!(
            cancel["job"]["state"].as_str(),
            Some("cancelling" | "cancelled")
        ),
        "{cancel}"
    );
    let unknown = call_opencode_fixture(
        &mut owner.0,
        "wait_await",
        json!({
            "target":{"kind":"workflow_run","run_id":"missing"}, "timeout_ms":500
        }),
    );
    assert_eq!(unknown["code"], "instance_or_session_required", "{unknown}");
    let wake = fixture.root.join("wake-submissions");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(8);
    while !wake.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(30));
    }
    assert_eq!(
        fs::read_to_string(wake).unwrap(),
        "ses_Interrupted synthetic-queue\n"
    );
    stop_opencode_fixture_owner(owner);
}

#[test]
fn isolated_owner_reads_job_after_restart() {
    use herder::application::automation_jobs::{JobRegistry, JobState};
    let fixture = Fixture::new();
    let profile = codex_fixture_profile(&fixture, "automation-fixture");
    fs::write(&fixture.profile, profile.to_string()).unwrap();
    let binary = fixture.root.join("herder-installed");
    fs::copy(env!("CARGO_BIN_EXE_herder_native_stdio"), &binary).unwrap();
    let jobs = JobRegistry::open(JobRegistry::owner_path(
        &fixture.db,
        "local-owner",
        "local",
        "codex-test",
    ))
    .unwrap();
    let job = jobs.start("session-convert", "fixture-key", None).unwrap();
    jobs.update(&job.id, |record| {
        record.state = JobState::Completed;
        record.result = Some(serde_json::json!({"receipt":"fixture-terminal"}));
    })
    .unwrap();
    drop(jobs);
    for _ in 0..2 {
        use std::io::Write;
        let mut child = Command::new(&binary)
            .arg("--trusted-owner-profile")
            .arg(&fixture.profile)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let request = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}},
            "name":"job_get","arguments":{"jobId":job.id}
        }});
        writeln!(child.stdin.take().unwrap(), "{request}").unwrap();
        let result = child.wait_with_output().unwrap();
        assert!(result.status.success());
        let response: serde_json::Value = serde_json::from_slice(&result.stdout).unwrap();
        assert_eq!(
            response["result"]["structuredContent"]["job"]["result"]["receipt"], "fixture-terminal",
            "{response}"
        );
    }
}

#[test]
fn coordination_wired_stdio_reads_shared_state_after_restart() {
    use serde_json::{Value, json};
    use std::io::{BufRead, BufReader, Write};

    let a = Fixture::new();
    let b = Fixture::new();
    let database = a.root.join("coordination.sqlite");
    let nested = a.root.join("nested");
    fs::create_dir(&nested).unwrap();
    let start = |fixture: &Fixture, session: &str, cwd: &std::path::Path| {
        fixture.migrate_v4();
        let adapter = fixture.root.join("coord-adapter.py");
        fs::write(&adapter, r#"import json, sys
for line in sys.stdin:
    request = json.loads(line)
    if request['method'] == 'initialize':
        value = {'harness':'chatgpt','capabilities':{'methods':['init','getSession','getSessionMessages','sendMessage'],'deliveryModes':['queue']}}
    elif request['method'] == 'init':
        value = None
    else:
        raise RuntimeError('coordination must not call the adapter')
    print(json.dumps({'jsonrpc':'2.0','id':request['id'],'result':value}),flush=True)
"#).unwrap();
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o600)).unwrap();
        fs::write(&fixture.profile, json!({
            "database":fixture.db,"gate":fixture.gate,"generation":"generation","owner":{
                "kind":"chatgpt","principal":session,"node":"node","instance":"coord-browser",
                "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":adapter,
                "code_home":fixture.root,"cwd":cwd,"ahap_env":{"AHAP_BROWSER_ACCOUNT_SCOPE":"b".repeat(64)},
                "caller_session":{"hostId":"node","harness":"chatgpt","nativeSessionId":session}
            }
        }).to_string()).unwrap();
    };
    start(&a, "owner-a", &a.root);
    start(&b, "owner-b", &nested);
    let run = |fixture: &Fixture, calls: &[(&str, Value)]| {
        let mut child = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"))
            .arg("--trusted-owner-profile")
            .arg(&fixture.profile)
            .env("AGENT_HERDER_COORDINATION_DB", &database)
            .env("AGENT_HERDER_CHANNEL_DIR", database.with_extension("channels"))
            .env("HOME", &a.root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        let mut output = BufReader::new(child.stdout.take().unwrap());
        let mut values = Vec::new();
        for (id, (name, args)) in calls.iter().enumerate() {
            writeln!(input,"{}",json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                "name":name,"arguments":args,"_meta":{
                    "io.modelcontextprotocol/protocolVersion":"2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities":{},
                    "io.modelcontextprotocol/clientInfo":{"name":"coord-wired-test","version":"1"}
                }
            }})).unwrap();
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            let response: Value = serde_json::from_str(&line)
                .unwrap_or_else(|_| panic!("empty or invalid owner response"));
            assert_eq!(response["result"]["isError"], false, "{response}");
            values.push(response["result"]["structuredContent"].clone());
        }
        drop(input);
        assert!(child.wait().unwrap().success());
        values
    };
    let written = run(
        &a,
        &[
            (
                "coordination_note_create",
                json!({"kind":"info","cwd":a.root,"message":"shared","authorSessionId":"owner-a"}),
            ),
            (
                "project_memory_write",
                json!({"topic":"coord","me":"a","id":"m","text":"saved"}),
            ),
        ],
    );
    let read = run(
        &b,
        &[
            ("coordination_note_list", json!({"cwd":nested})),
            ("project_memory_read", json!({"topic":"coord"})),
        ],
    );
    assert_eq!(read[0]["notes"], json!([written[0]["note"]]));
    assert_eq!(read[1]["records"][0]["text"], "saved");

    // The lists other harnesses keep in their own files are seen by the project name.
    let transcript = a.root.join(".claude-work/projects/-work-coord/s-1.jsonl");
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    fs::write(
        &transcript,
        json!({"type":"assistant","sessionId":"s-1","cwd":"/work/coord","message":{"content":[
            {"type":"tool_use","id":"t","name":"TodoWrite","input":{"todos":[{"content":"draw","status":"pending"}]}}
        ]}})
        .to_string(),
    )
    .unwrap();
    fs::create_dir_all(a.root.join(".zcode/cli/db")).unwrap();
    fs::write(a.root.join(".zcode/cli/db/db.sqlite"), "only a broken file, not a database").unwrap();
    let topic = database.with_extension("channels").join("topics/coord.jsonl");
    let before = fs::read(&topic).unwrap();
    let listed = &run(&a, &[("goal_list", json!({"topic":"coord"}))])[0]["harnesses"];
    assert_eq!(listed["sessions"][0]["harness"], "claude", "{listed}");
    assert_eq!(listed["sessions"][0]["remaining"], json!(["draw"]));
    assert_eq!(listed["unavailable"][0]["harness"], "zcode");
    assert_eq!(fs::read(&topic).unwrap(), before, "nothing is copied into the topic");
}

#[test]
fn trusted_direct_ahap_profiles_open() {
    let fixture = Fixture::new();
    let executable = fs::canonicalize("/usr/bin/true").unwrap();
    for kind in [
        "qoder",
        "hermes",
        "fast-agent-archive",
        "minimax",
        "minimax-code",
        "acp",
        "external-ahap",
        "external",
        "new-adapter",
    ] {
        let profile = serde_json::json!({"database":fixture.db,"gate":fixture.gate,"generation":"generation",
            "owner":{"kind":kind,"principal":"qa","node":"local","instance":"qa","executable":executable,
            "code_home":fixture.root,"cwd":fixture.root,"ahap_args":[]}});
        fs::write(&fixture.profile, profile.to_string()).unwrap();
        assert!(
            scoped_profile::open_owner(&fixture.profile)
                .unwrap()
                .owner
                .has_ahap_runner(),
            "{kind}"
        );
    }
}
