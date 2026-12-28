use super::*;
use std::path::Path;

/// Production incident 25.12: an age-based sweep deleted the empty workspace
/// directory of the OpenCode owner. The next restart left that owner offline
/// with `exec_invalid_cwd` and the rollout rolled back. A deleted workspace is
/// created again, and the owner serves as before.
#[test]
fn deleted_owner_workspace_is_created_again() {
    start_with_first_workspace(|root| root.join("deleted/workspace"), true);
}

/// Production incident 21.12: one owner's workspace could not be opened, so
/// its default native exec policy failed with `exec_invalid_cwd` and the whole
/// multi-owner core exited. An unusable workspace must only remove native
/// exec from the offline fallback of that owner; the other owners keep serving.
/// Run it unprivileged (as CI does): root skips the default native exec.
#[test]
fn unusable_owner_workspace_does_not_stop_multi_owner_startup() {
    start_with_first_workspace(
        |root| {
            fs::write(root.join("occupied"), "").unwrap();
            root.join("occupied/workspace")
        },
        false,
    );
}

/// Start a real core with two owners; only the first one gets `workspace`.
fn start_with_first_workspace(workspace: impl Fn(&Path) -> PathBuf, serves: bool) {
    let fixtures = [Fixture::new(), Fixture::new()];
    for (i, f) in fixtures.iter().enumerate() {
        f.migrate_v4();
        let adapter = f.root.join("ready-adapter.py");
        fs::write(&adapter, r#"import json,os,sys
home=os.environ['HOME']
for line in sys.stdin:
 r=json.loads(line);m=r['method']
 if m=='initialize':v={'harness':'codex','capabilities':{'methods':['init','listSessions','getSession','getSessionMessages','sendMessage','createSession'],'deliveryModes':['queue']}}
 elif m=='init':v=None
 elif m=='getSession':v={'id':r['params']['id'],'harness':'codex','status':'idle','cwd':home}
 elif m in ('listSessions','getSessionMessages'):v=[]
 else:raise Exception(m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#).unwrap();
        fs::set_permissions(&adapter, fs::Permissions::from_mode(0o700)).unwrap();
        let cwd = if i == 0 {
            workspace(&f.root)
        } else {
            f.root.clone()
        };
        fs::write(
            &f.profile,
            serde_json::json!({"database":f.db,"gate":f.gate,"generation":"generation","owner":{
            "kind":"codex","principal":"owner","node":"node","instance":format!("cwd-{i}"),
            "executable":fs::canonicalize("/usr/bin/python3").unwrap(),"ahap_script":adapter,
            "code_home":f.root,"cwd":cwd}})
            .to_string(),
        )
        .unwrap();
    }
    let driver = fixtures[1].root.join("probe-cwd.py");
    fs::write(&driver, r#"import json,os,select,signal,subprocess,sys,time
serves=sys.argv[2]=='true'
args=[sys.argv[1]]
for profile in sys.argv[3:]:args+=['--trusted-owner-profile',profile]
p=subprocess.Popen(args,stdin=subprocess.PIPE,stdout=subprocess.PIPE,stderr=subprocess.PIPE,start_new_session=True)
pending=b'';seq=0
meta={'io.modelcontextprotocol/protocolVersion':'2026-07-28','io.modelcontextprotocol/clientCapabilities':{},'io.modelcontextprotocol/clientInfo':{'name':'cwd-fixture','version':'1'}}
def call(method,params,timeout=5):
 global seq,pending
 seq+=1;params['_meta']=meta
 p.stdin.write((json.dumps({'jsonrpc':'2.0','id':seq,'method':method,'params':params})+'\n').encode());p.stdin.flush()
 deadline=time.monotonic()+timeout
 while b'\n' not in pending:
  assert select.select([p.stdout],[],[],max(0,deadline-time.monotonic()))[0],'no reply'
  chunk=os.read(p.stdout.fileno(),65536);assert chunk,'core exited before reply: '+p.stderr.read().decode()
  pending+=chunk
 line,pending=pending.split(b'\n',1)
 reply=json.loads(line);assert reply['id']==seq and 'result' in reply,reply
 return reply['result']
try:
 call('server/discover',{},timeout=17)
 rows=call('tools/call',{'name':'discover_instances','arguments':{}})['structuredContent']['instances']
 assert sorted(row['instance_ref'] for row in rows)==['cwd-0','cwd-1'],rows
 healthy=next(row for row in rows if row['instance_ref']=='cwd-1')
 assert healthy.get('availability','available')!='unavailable',healthy
 degraded=next(row for row in rows if row['instance_ref']=='cwd-0')
 if serves:assert degraded.get('availability','available')!='unavailable',degraded
 else:assert degraded['availability']=='unavailable' and degraded.get('reason'),degraded
 result=call('tools/call',{'name':'session_list','arguments':{'instance_ref':'cwd-1','node_ref':'node'}})
 assert not result.get('isError'),result
 if serves:
  result=call('tools/call',{'name':'session_list','arguments':{'instance_ref':'cwd-0','node_ref':'node'}})
  assert not result.get('isError'),result
 else:
  result=call('tools/call',{'name':'session_create','arguments':{'instance_ref':'cwd-0','prompt':'must not be sent','request_key':'offline-once'}})
  assert result['isError'] and result['structuredContent']['code']=='owner_adapter_unavailable',result
finally:
 try:os.killpg(p.pid,signal.SIGKILL)
 except ProcessLookupError:pass
 p.wait(timeout=5)
# Native exec is only reached for an unprivileged service account; as root the
# default policy is skipped before the cwd check, so the warning is absent.
if os.geteuid()!=0 and os.getegid()!=0:
 err=p.stderr.read().decode()
 if serves:assert 'owner workspace was missing, created again instance=cwd-0' in err,err
 else:assert 'owner native exec unavailable instance=cwd-0 cause=exec_invalid_cwd' in err,err
"#).unwrap();
    let binary = std::env::var_os("HERDER_V1_CANDIDATE_BINARY")
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_herder_native_stdio").into());
    let result = Command::new("/usr/bin/python3")
        .env_remove("CODEX_THREAD_ID")
        .arg(driver)
        .arg(binary)
        .arg(serves.to_string())
        .args(fixtures.iter().map(|f| &f.profile))
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}
