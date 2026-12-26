use super::*;
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    sync::mpsc::RecvTimeoutError,
    time::{SystemTime, UNIX_EPOCH},
};
struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn fixture(body: &str, timeout: Duration) -> (Fixture, AhapClient) {
    fixture_mode(body, timeout, false)
}
fn fixture_mode(body: &str, timeout: Duration, lazy: bool) -> (Fixture, AhapClient) {
    fixture_harness(body, timeout, lazy, "opencode")
}
fn fixture_harness(body: &str, timeout: Duration, lazy: bool, harness: &str) -> (Fixture, AhapClient) {
    let dir = tempfile::Builder::new()
        .prefix("herder-ahap-")
        .tempdir()
        .unwrap()
        .keep();
    let executable = dir.join("adapter");
    fs::write(&executable, body).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let config = AhapConfig {
        instance_id: "node-a/profile-a".into(),
        harness: harness.into(),
        executable: fs::canonicalize("/usr/bin/python3").unwrap(),
        args: vec![executable.to_string_lossy().into_owned()],
        cwd: dir.clone(),
        env: vec![(
            "TRACE".into(),
            dir.join("trace").to_string_lossy().into_owned(),
        )],
        timeout,
    };
    let c = if lazy {
        AhapClient::open_lazy_init(config)
    } else {
        AhapClient::open(config)
    }
    .unwrap();
    (Fixture(dir), c)
}
const SCRIPT: &str = r##"#!/usr/bin/python3
import json,os,sys,time
for line in sys.stdin:
 r=json.loads(line); m=r['method']
 with open(os.environ['TRACE'],'a') as f:f.write(m+'\n')
 if m=='initialize':
  assert r['params']['harness']=='opencode' and os.environ['AHAP_VERSION']=='0.1'
  v={'harness':'opencode','name':'fixture','capabilities':{'methods':['init','createSession','sendMessage','getSessionMessages']}}
 elif m=='init':v=None
 elif m=='sendMessage':time.sleep(1);v={'admission':'accepted','nativeInputMessageId':'msg'}
 elif m=='createSession':v={'id':'ses_fixture'}
 else:v=[]
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"##;
#[test]
fn session_list_recovers_after_runner_exit() {
    let script = SCRIPT.replace(
        "'getSessionMessages'",
        "'getSessionMessages','listSessions'",
    );
    let script = format!("{script} if m=='listSessions': sys.exit(0)\n");
    let (_fixture, client) = fixture(&script, Duration::from_secs(2));
    assert!(client.call("listSessions", json!({})).is_ok());
    let lease = client
        .checkout(Instant::now() + Duration::from_secs(2))
        .unwrap();
    assert!(matches!(
        lease
            .state
            .as_ref()
            .unwrap()
            .rx
            .recv_timeout(Duration::from_secs(2)),
        Err(RecvTimeoutError::Disconnected)
    ));
    drop(lease);
    assert!(client.call("listSessions", json!({})).is_err());
    assert_eq!(client.call("listSessions", json!({})).unwrap(), json!([]));
}

#[test]
fn history_read_recovers_after_idle_runner_exits() {
    let script = format!("{SCRIPT} if m=='getSessionMessages': sys.exit(0)\n");
    let (_fixture, client) = fixture(&script, Duration::from_secs(2));
    assert!(client.call("getSessionMessages", json!({})).is_ok());
    let lease = client
        .checkout(Instant::now() + Duration::from_secs(2))
        .unwrap();
    // EOF proves the child closed stdout after its last complete reply.
    assert!(matches!(
        lease
            .state
            .as_ref()
            .unwrap()
            .rx
            .recv_timeout(Duration::from_secs(2)),
        Err(RecvTimeoutError::Disconnected)
    ));
    drop(lease);
    assert!(client.call("getSessionMessages", json!({})).is_err());
    assert_eq!(
        client.call("getSessionMessages", json!({})).unwrap(),
        json!([])
    );
}

#[test]
fn history_read_after_transport_exit_does_not_replay_send() {
    let script = SCRIPT.replace("time.sleep(1);v=", "sys.exit(0);v=");
    let (f, client) = fixture(&script, Duration::from_secs(2));
    assert!(client.call("getSessionMessages", json!({})).is_ok());
    assert!(client.call("sendMessage", json!({})).is_err());
    assert_eq!(
        client.call("getSessionMessages", json!({})).unwrap(),
        json!([])
    );
    let trace = fs::read_to_string(f.0.join("trace")).unwrap();
    assert_eq!(trace.lines().filter(|m| *m == "sendMessage").count(), 1);
}

#[test]
fn capabilities_and_instance_are_explicit() {
    let (f, c) = fixture(SCRIPT, Duration::from_secs(2));
    assert_eq!(c.instance_id(), "node-a/profile-a");
    assert_eq!(c.harness(), "opencode");
    assert!(c.supports("createSession"));
    assert!(matches!(
        c.call("deleteSession", json!({})),
        Err(AhapError::Unsupported)
    ));
    assert_eq!(
        c.call("createSession", json!({"options":{}})).unwrap()["id"],
        "ses_fixture"
    );
    drop(c);
    assert_eq!(
        fs::read_to_string(f.0.join("trace"))
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["initialize", "init", "createSession"]
    );
}
const LAZY_SCRIPT: &str = r##"import json,os,sys,time
for line in sys.stdin:
 r=json.loads(line); m=r['method']
 with open(os.environ['TRACE'],'a') as f:f.write(m+'\n')
 if m=='initialize': v={'harness':'opencode','capabilities':{'methods':['init','getSessionMessages','sendMessage']}}
 elif m=='init':
  mode=open('mode').read() if os.path.exists('mode') else 'ok'
  if mode=='timeout': time.sleep(2)
  if mode=='denied':
   print(json.dumps({'jsonrpc':'2.0','id':r['id'],'error':{'code':-32000,'message':'wrong scope'}}),flush=True);continue
  v=None
 else: v={'data':'fixture'}
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"##;
#[test]
fn lazy_init_is_deferred_and_serialized() {
    let (f, c) = fixture_mode(LAZY_SCRIPT, Duration::from_secs(2), true);
    assert_eq!(
        fs::read_to_string(f.0.join("trace")).unwrap(),
        "initialize\n"
    );
    assert!(c.supports("getSessionMessages"));
    let c = std::sync::Arc::new(c);
    let workers: Vec<_> = (0..4)
        .map(|_| {
            let c = c.clone();
            std::thread::spawn(move || c.call("getSessionMessages", json!({})).unwrap())
        })
        .collect();
    for worker in workers {
        assert_eq!(worker.join().unwrap()["data"], "fixture");
    }
    let trace = fs::read_to_string(f.0.join("trace")).unwrap();
    assert_eq!(
        trace.lines().collect::<Vec<_>>(),
        [
            "initialize",
            "init",
            "getSessionMessages",
            "getSessionMessages",
            "getSessionMessages",
            "getSessionMessages"
        ]
    );
}
#[test]
fn lazy_init_wrong_scope_and_timeout_fail_closed_without_replay() {
    for mode in ["denied", "timeout"] {
        let (f, c) = fixture_mode(LAZY_SCRIPT, Duration::from_millis(300), true);
        fs::write(f.0.join("mode"), mode).unwrap();
        assert!(matches!(
            c.call("sendMessage", json!({})),
            Err(AhapError::Initialization { phase: "init", .. })
        ));
        assert!(matches!(
            c.call("getSessionMessages", json!({})),
            Err(AhapError::Unavailable)
        ));
        assert_eq!(
            fs::read_to_string(f.0.join("trace")).unwrap(),
            "initialize\ninit\n"
        );
    }
}
#[test]
fn initialize_harness_must_match_the_trusted_configuration() {
    let dir = std::env::temp_dir().join(format!(
        "herder-ahap-harness-mismatch-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    let _f = Fixture(dir.clone());
    let script = dir.join("adapter");
    fs::write(
        &script,
        "#!/usr/bin/python3\nimport json,sys\nr=json.loads(sys.stdin.readline())\nprint(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':{'harness':'opencode','capabilities':{'methods':[]}}}),flush=True)\n",
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700)).unwrap();
    let result = AhapClient::open(AhapConfig {
        instance_id: "node-a/profile-a".into(),
        harness: "zcode".into(),
        executable: fs::canonicalize("/usr/bin/python3").unwrap(),
        args: vec![script.to_string_lossy().into_owned()],
        cwd: dir,
        env: vec![],
        timeout: Duration::from_secs(2),
    });
    assert!(matches!(result, Err(AhapError::Protocol)));
}
#[test]
fn startup_failure_identifies_init_phase_without_echoing_remote_secrets() {
    let dir = std::env::temp_dir().join(format!(
        "ahap-init-diagnostic-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&dir).unwrap();
    let _fixture = Fixture(dir.clone());
    let script = dir.join("adapter.py");
    fs::write(&script, r#"import json,sys
for line in sys.stdin:
 r=json.loads(line)
 if r['method']=='initialize': v={'result':{'harness':'codex','capabilities':{'methods':['init']}}}
 else: v={'error':{'code':-32000,'message':'SECRET remote credential','data':{'outcome':'read_failed'}}}
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],**v}),flush=True)
"#).unwrap();
    let error = AhapClient::open(AhapConfig {
        instance_id: "one".into(),
        harness: "codex".into(),
        executable: fs::canonicalize("/usr/bin/python3").unwrap(),
        args: vec![script.to_string_lossy().into_owned()],
        cwd: dir,
        env: vec![],
        timeout: Duration::from_secs(2),
    })
    .err()
    .unwrap();
    let text = format!("{error:?}");
    assert!(text.contains("init") && text.contains("Remote"), "{text}");
    assert!(!text.contains("SECRET"), "{text}");
}

#[test]
fn unwinding_checked_out_state_poisons_the_runner_without_replay() {
    let (f, client) = fixture(SCRIPT, Duration::from_secs(2));
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _lease = client
            .checkout(Instant::now() + Duration::from_secs(1))
            .unwrap();
        panic!("fixture RPC panic");
    }));
    assert!(result.is_err());
    assert!(matches!(
        client.call("createSession", json!({})),
        Err(AhapError::Unavailable)
    ));
    assert!(
        !fs::read_to_string(f.0.join("trace"))
            .unwrap()
            .contains("createSession")
    );
}

#[test]
fn waiting_for_busy_adapter_is_bounded_and_does_not_poison_it() {
    let (f, mut client) = fixture(SCRIPT, Duration::from_secs(2));
    client.timeout = Duration::from_millis(100);
    let client = std::sync::Arc::new(client);
    let lease = client
        .checkout(Instant::now() + Duration::from_secs(1))
        .unwrap();
    let concurrent = client.clone();
    let (sent, received) = mpsc::channel();
    let thread = thread::spawn(move || {
        sent.send(concurrent.call("sendMessage", json!({})))
            .unwrap();
    });
    assert!(matches!(
        received.recv_timeout(Duration::from_secs(1)).unwrap(),
        Err(AhapError::BeforeSend)
    ));
    assert!(
        !fs::read_to_string(f.0.join("trace"))
            .unwrap()
            .contains("sendMessage")
    );
    drop(lease);
    thread.join().unwrap();
    assert!(client.call("createSession", json!({})).is_ok());
}

#[test]
fn lazy_init_and_operation_share_one_deadline() {
    let script = SCRIPT
        .replace(
            "elif m=='init':v=None",
            "elif m=='init':time.sleep(.2);v=None",
        )
        .replace("time.sleep(1)", "time.sleep(.2)");
    let (f, mut client) = fixture_mode(&script, Duration::from_secs(2), true);
    client.timeout = Duration::from_millis(300);
    let started = Instant::now();
    assert!(matches!(
        client.call("sendMessage", json!({})),
        Err(AhapError::OutcomeUnknown)
    ));
    assert!(started.elapsed() < Duration::from_secs(1));
    assert!(matches!(
        client.call("sendMessage", json!({})),
        Err(AhapError::Unavailable)
    ));
    let trace = fs::read_to_string(f.0.join("trace")).unwrap();
    assert_eq!(trace.lines().filter(|m| *m == "init").count(), 1);
    assert_eq!(trace.lines().filter(|m| *m == "sendMessage").count(), 1);
}

#[test]
fn startup_handshakes_share_one_deadline() {
    let (f, client) = fixture(SCRIPT, Duration::from_secs(2));
    drop(client);
    let script = SCRIPT
        .replace(
            "if m=='initialize':",
            "if m=='initialize':\n  time.sleep(.2)",
        )
        .replace(
            "elif m=='init':v=None",
            "elif m=='init':time.sleep(.2);v=None",
        );
    fs::write(f.0.join("adapter"), script).unwrap();
    let started = Instant::now();
    let result = AhapClient::open(AhapConfig {
        instance_id: "node-a/profile-a".into(),
        harness: "opencode".into(),
        executable: fs::canonicalize("/usr/bin/python3").unwrap(),
        args: vec![f.0.join("adapter").to_string_lossy().into_owned()],
        cwd: f.0.clone(),
        env: vec![(
            "TRACE".into(),
            f.0.join("startup-trace").to_string_lossy().into_owned(),
        )],
        timeout: Duration::from_millis(300),
    });
    assert!(matches!(result, Err(AhapError::Initialization { .. })));
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[path = "ahap/tests/timeout_recovery.rs"]
mod timeout_recovery;
#[test]
fn blocked_stdin_is_bounded_and_never_retried() {
    let script = r##"#!/usr/bin/python3
import json,sys,time
r=json.loads(sys.stdin.readline())
print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':{'harness':'opencode','capabilities':{'methods':['sendMessage']}}}),flush=True)
time.sleep(5)
"##;
    let (_f, mut c) = fixture(script, Duration::from_secs(2));
    c.timeout = Duration::from_millis(150);
    let started = Instant::now();
    assert!(matches!(
        c.call("sendMessage", json!({"payload":"x".repeat(1024*1024)})),
        Err(AhapError::OutcomeUnknown)
    ));
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(matches!(
        c.call("sendMessage", json!({})),
        Err(AhapError::Unavailable)
    ));
}
#[test]
fn ambiguous_result_and_null_error_poisons_connection() {
    let script = r##"#!/usr/bin/python3
import json,sys
for line in sys.stdin:
 r=json.loads(line)
 if r['method']=='initialize':v={'harness':'opencode','capabilities':{'methods':['sendMessage']}};frame={'jsonrpc':'2.0','id':r['id'],'result':v}
 else:frame={'jsonrpc':'2.0','id':r['id'],'result':{'ok':True},'error':None}
 print(json.dumps(frame),flush=True)
"##;
    let (_f, c) = fixture(script, Duration::from_secs(2));
    assert!(matches!(
        c.call("sendMessage", json!({})),
        Err(AhapError::OutcomeUnknown)
    ));
    assert!(matches!(
        c.call("sendMessage", json!({})),
        Err(AhapError::Unavailable)
    ));
}

/// A runner that says `concurrentReads` answers a read while a send is still in flight; the client
/// lets that read overtake the call instead of making it wait in the queue.
const CONCURRENT: &str = r##"#!/usr/bin/python3
import json,os,sys,threading,time
lock=threading.Lock()
def reply(i,v):
  with lock: print(json.dumps({'jsonrpc':'2.0','id':i,'result':v}),flush=True)
for line in sys.stdin:
 r=json.loads(line); m=r['method']; i=r['id']
 if m=='initialize':
  reply(i,{'harness':'opencode','name':'fixture','capabilities':{'concurrentReads':CONC,'methods':['init','sendMessage','listSessions','getSessionMessages']}})
 elif m=='init':reply(i,None)
 elif m=='sendMessage':threading.Timer(1.5,reply,[i,{'admission':'accepted','nativeInputMessageId':'msg'}]).start()
 else:reply(i,['read',i])
"##;

#[test]
fn a_read_overtakes_a_long_call_only_for_a_runner_that_can_answer_it() {
    for (advertised, overtakes) in [("True", true), ("False", false)] {
        let script = CONCURRENT.replace("CONC", advertised);
        let (_fixture, client) = fixture(&script, Duration::from_secs(5));
        let client = std::sync::Arc::new(client);
        let send = {
            let client = client.clone();
            thread::spawn(move || client.call("sendMessage", json!({"options":{"message":"hi","inputId":"k"}})))
        };
        thread::sleep(Duration::from_millis(300));
        let started = Instant::now();
        let read = client.call("listSessions", json!({}));
        let waited = started.elapsed();
        assert!(read.is_ok(), "{advertised}: {read:?}");
        assert_eq!(waited < Duration::from_millis(900), overtakes, "{advertised}: waited {waited:?}");
        // The side read is a read of its own: the call in flight still finishes normally, once.
        assert!(send.join().unwrap().is_ok(), "{advertised}");
        let id = read.unwrap();
        if overtakes {
            assert!(id[1].as_u64().unwrap() >= side::BASE, "side reads use ids of their own range: {id}");
        }
        // After the call the connection is as usable as before.
        assert!(client.call("getSessionMessages", json!({"id":"s"})).is_ok());
    }
}

/// Reads that start in the same moment (the recovery scan and a caller's own read) share one pipe to the runner. The pipe
/// being busy for a moment is no refusal: every read waits for its turn within its own deadline.
#[test]
fn reads_that_start_together_all_reach_the_runner() {
    let (_fixture, client) = fixture(&CONCURRENT.replace("CONC", "True"), Duration::from_secs(10));
    let gate = std::sync::Barrier::new(8);
    let failures: Vec<String> = thread::scope(|scope| {
        let readers: Vec<_> = (0..8)
            .map(|_| {
                scope.spawn(|| {
                    gate.wait();
                    (0..50)
                        .filter_map(|_| client.call("getSessionMessages", json!({"id":"s"})).err())
                        .map(|error| format!("{error:?}"))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        readers.into_iter().flat_map(|reader| reader.join().unwrap()).collect()
    });
    assert!(failures.is_empty(), "{} of 400 reads refused, first: {:?}", failures.len(), failures.first());
}

#[test]
fn idle_runner_exit_recovers_on_first_write_without_read() {
    let script = format!("{SCRIPT} if m=='init' and not os.path.exists('exited'):\n  open('exited','w').close(); sys.exit(0)\n");
    let (f, client) = fixture(&script, Duration::from_secs(2));
    let lease = client.checkout(Instant::now() + Duration::from_secs(2)).unwrap();
    // A real process closed its stdout; no sleep or preceding read to wake it.
    assert!(matches!(lease.state.as_ref().unwrap().rx.recv_timeout(Duration::from_secs(2)), Err(RecvTimeoutError::Disconnected)));
    drop(lease);
    assert_eq!(client.call("createSession", json!({})).unwrap(), json!({"id":"ses_fixture"}));
    assert_eq!(fs::read_to_string(f.0.join("trace")).unwrap(), "initialize\ninit\ninitialize\ninit\ncreateSession\n");
}

#[test]
fn a_runner_that_exits_after_receiving_mutation_is_not_restarted() {
    let script = SCRIPT.replace("elif m=='createSession':v={'id':'ses_fixture'}", "elif m=='createSession':sys.exit(0)");
    let (f, client) = fixture(&script, Duration::from_secs(2));
    assert!(matches!(client.call("createSession", json!({})), Err(AhapError::OutcomeUnknown)));
    assert!(matches!(client.call("createSession", json!({})), Err(AhapError::Unavailable)));
    assert_eq!(fs::read_to_string(f.0.join("trace")).unwrap(), "initialize\ninit\ncreateSession\n");
}

#[test]
fn two_runners_that_close_stdin_before_a_mutation_are_not_restarted_forever() {
    // The fake runner closes stdin before replying to init, which proves the
    // very first write syscall cannot accept any bytes, even if EOF races.
    let script = SCRIPT.replace("elif m=='init':v=None", "elif m=='init':os.close(0);v=None");
    let (f, client) = fixture(&script, Duration::from_secs(2));
    let result = client.call("createSession", json!({}));
    assert!(matches!(result, Err(AhapError::NotSubmitted(ref reason)) if reason.contains("replacement runner closed") || reason.contains("restart failed")), "{result:?}");
    assert_eq!(fs::read_to_string(f.0.join("trace")).unwrap(), "initialize\ninit\ninitialize\ninit\n");
}

#[test]
fn owner_managed_runner_requires_a_fresh_owner_claim() {
    let script = format!("{SCRIPT} if m=='init': sys.exit(0)\n");
    let (f, initial) = fixture(&script, Duration::from_secs(2));
    let config = initial.live().config.clone();
    drop(initial);
    fs::write(f.0.join("trace"), "").unwrap();
    let held = fs::File::create(f.0.join("owner-lock")).unwrap();
    let client = AhapClient::open_bounded_startup_holding(config, false, Duration::from_secs(2), Some(held)).unwrap();
    let lease = client.checkout(Instant::now() + Duration::from_secs(2)).unwrap();
    assert!(matches!(lease.state.as_ref().unwrap().rx.recv_timeout(Duration::from_secs(2)), Err(RecvTimeoutError::Disconnected)));
    drop(lease);
    let result = client.call("createSession", json!({}));
    assert!(matches!(result, Err(AhapError::NotSubmitted(ref reason)) if reason.contains("reacquire writer lease")), "{result:?}");
    assert_eq!(fs::read_to_string(f.0.join("trace")).unwrap(), "initialize\ninit\n");
}

#[test]
fn replacement_capability_change_reports_reason_and_never_writes() {
    let script = SCRIPT.replace(" elif m=='init':", "  if os.path.exists('exited'):v['capabilities']['changed']=True\n elif m=='init':");
    let script = format!("{script} if m=='init' and not os.path.exists('exited'):\n  open('exited','w').close(); sys.exit(0)\n");
    let (f, client) = fixture(&script, Duration::from_secs(2));
    let lease = client.checkout(Instant::now() + Duration::from_secs(2)).unwrap();
    assert!(matches!(lease.state.as_ref().unwrap().rx.recv_timeout(Duration::from_secs(2)), Err(RecvTimeoutError::Disconnected)));
    drop(lease);
    let result = client.call("createSession", json!({}));
    assert!(matches!(result, Err(AhapError::NotSubmitted(ref reason)) if reason.contains("capabilities")), "{result:?}");
    assert_eq!(fs::read_to_string(f.0.join("trace")).unwrap(), "initialize\ninit\ninitialize\ninit\n");
}

#[path = "ahap/tests/create_queue.rs"]
mod create_queue;

#[path = "ahap/tests/create_recovery_budget.rs"]
mod create_recovery_budget;

const SLOW_NATIVE_LIST: &str = r##"#!/usr/bin/python3
import json,os,sys
trace=os.environ['TRACE']
def record(s):
 with open(trace,'a') as f: f.write(s+'\n')
def reply(i,v): print(json.dumps({'jsonrpc':'2.0','id':i,'result':v}),flush=True)
pending=None
count=0
for line in sys.stdin:
 r=json.loads(line); m=r['method']; i=r['id']
 if m=='initialize':
  record('start '+str(os.getpid()))
  reply(i,{'harness':'opencode','name':'fixture','capabilities':{'concurrentReads':True,'methods':['init','listSessions','getSessionMessages']}})
 elif m=='init': reply(i,None)
 elif m=='listSessions':
  count+=1; record('list')
  if count==1: pending=i
  elif pending is None: reply(i,{'count':count,'pid':os.getpid()})
 elif m=='getSessionMessages':
  if pending is not None: reply(pending,{'late':True}); pending=None
  reply(i,{'count':count,'pid':os.getpid()})
"##;

#[test]
fn slow_native_list_releases_checkout_without_restarting_or_resending() {
    let (fixture, client) = fixture(SLOW_NATIVE_LIST, Duration::from_secs(12));
    let trace = fixture.0.join("trace");
    let started = fs::read_to_string(&trace).unwrap();
    let pid: u64 = started.lines().next().unwrap().strip_prefix("start ").unwrap().parse().unwrap();
    let client = std::sync::Arc::new(client);
    let first = {
        let client = client.clone();
        thread::spawn(move || client.call_bounded_listing(json!({})))
    };
    let marker_deadline = Instant::now() + Duration::from_secs(3);
    while !fs::read_to_string(&trace).unwrap().lines().any(|line| line == "list") {
        assert!(Instant::now() < marker_deadline, "native list never reached the fixture");
        thread::sleep(Duration::from_millis(2));
    }
    // The first observation is still unanswered. Neither a concurrent caller
    // nor one arriving after the deadline may submit another native inventory.
    let concurrent = client.call_bounded_listing(json!({}));
    let initial = first.join().unwrap();
    assert!(matches!(&initial, Err(AhapError::Read(ReadFailure::RpcTimeout))), "{initial:?}");
    assert!(matches!(&concurrent, Err(AhapError::Read(ReadFailure::QueueTimeout))), "{concurrent:?}");
    let after_timeout = client.call_bounded_listing(json!({}));
    assert!(matches!(&after_timeout, Err(AhapError::Read(ReadFailure::QueueTimeout))), "{after_timeout:?}");
    assert_eq!(fs::read_to_string(&trace).unwrap().lines().filter(|line| *line == "list").count(), 1);
    // This read releases the fixture's late list response first, then replies
    // under its own ID. No restart and no blocking checkout may have survived the deadline.
    let next = client.call("getSessionMessages", json!({"id":"fixture"})).unwrap();
    assert_eq!(next, json!({"count":1,"pid":pid}));
    let fresh = client.call_bounded_listing(json!({})).unwrap();
    assert_eq!(fresh, json!({"count":2,"pid":pid}));
    assert_eq!(fs::read_to_string(&trace).unwrap().lines().filter(|line| line.starts_with("start ")).count(), 1);
}

#[test]
fn public_native_list_wait_is_capped_below_the_configured_runner_timeout() {
    let (fixture, client) = fixture(SLOW_NATIVE_LIST, Duration::from_secs(12));
    let trace = fixture.0.join("trace");
    let started = Instant::now();
    let failure = client.call_bounded_listing(json!({}));
    assert!(matches!(&failure, Err(AhapError::Read(ReadFailure::RpcTimeout))), "{failure:?}");
    assert!(started.elapsed() < Duration::from_secs(8), "bounded list exceeded its three-second policy");
    assert_eq!(fs::read_to_string(&trace).unwrap().lines().filter(|line| *line == "list").count(), 1);
    assert!(client.call("getSessionMessages", json!({"id":"fixture"})).is_ok());
}

#[test]
fn healthy_public_lists_wait_for_the_first_then_get_their_own_result() {
    let (fixture, client) = fixture(SLOW_NATIVE_LIST, Duration::from_secs(12));
    let trace = fixture.0.join("trace");
    let client = std::sync::Arc::new(client);
    let first = {
        let client = client.clone();
        thread::spawn(move || client.call_bounded_listing(json!({})))
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    while !fs::read_to_string(&trace).unwrap().lines().any(|line| line == "list") {
        assert!(Instant::now() < deadline, "first list did not reach the fixture");
        thread::yield_now();
    }
    let (done, result) = std::sync::mpsc::sync_channel(1);
    let second = {
        let client = client.clone();
        thread::spawn(move || done.send(client.call_bounded_listing(json!({}))).unwrap())
    };
    while !second.is_finished() && client.live().side.in_flight() < 2 {
        assert!(Instant::now() < deadline, "second list never entered the side read");
        thread::yield_now();
    }
    // Withhold the first reply until the second is pending. An immediate
    // refusal is observably wrong, not a successful shared result.
    assert!(matches!(result.recv_timeout(Duration::from_millis(100)), Err(RecvTimeoutError::Timeout)));
    // The fixture releases the first list only after this independent history read.
    let history = client.call("getSessionMessages", json!({"id":"fixture"})).unwrap();
    assert_eq!(history["count"], 1);
    assert_eq!(first.join().unwrap().unwrap(), json!({"late":true}));
    assert_eq!(result.recv_timeout(Duration::from_secs(3)).unwrap().unwrap()["count"], 2);
    second.join().unwrap();
}

#[test]
fn public_list_that_never_replies_expires_at_runner_timeout() {
    let script = SLOW_NATIVE_LIST.replace("elif pending is None: reply(i,", "else: reply(i,");
    let (fixture, client) = fixture(&script, Duration::from_secs(4));
    let trace = fixture.0.join("trace");
    let first = client.call_bounded_listing(json!({}));
    assert!(matches!(&first, Err(AhapError::Read(ReadFailure::RpcTimeout))), "{first:?}");
    // No history call or late reply releases the old id. A new call waits for
    // its expiry, then reaches the same runner within its own public budget.
    let second = client.call_bounded_listing(json!({})).unwrap();
    assert_eq!(second["count"], 2);
    let log = fs::read_to_string(&trace).unwrap();
    assert_eq!(log.lines().filter(|line| *line == "list").count(), 2);
    assert_eq!(log.lines().filter(|line| line.starts_with("start ")).count(), 1);
}
