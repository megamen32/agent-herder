//! Swap scenarios against real python3 runners. Every test has its own temp dir; the runners
//! append to a trace file, which is the only evidence of what each one was asked.
use super::shutdown::wait_until;
use super::*;
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

const DEFAULTS: [(&str, &str); 7] = [
    ("@EXIT_INIT@", "False"),
    ("@ERR_INIT@", "False"),
    ("@INIT_ERR@", "False"),
    ("@DIE@", "False"),
    ("@SEND_SLEEP@", "0"),
    ("@METHODS@", "['init','sendMessage','createSession','listSessions']"),
    ("@CONC@", "False"),
];

const RUNNER: &str = r##"#!/usr/bin/python3
import json,os,sys,threading,time
NAME='@NAME@'
TRACE=os.environ['TRACE']
def trace(s):
 with open(TRACE,'a') as f:f.write(NAME+' '+s+'\n')
trace('start '+str(os.getpid()))
lock=threading.Lock()
def reply(i,v):
 with lock:print(json.dumps({'jsonrpc':'2.0','id':i,'result':v}),flush=True)
def refuse(i):
 with lock:print(json.dumps({'jsonrpc':'2.0','id':i,'error':{'code':-32000,'message':'refused'}}),flush=True)
for line in sys.stdin:
 r=json.loads(line); m=r['method']; i=r['id']
 trace(m)
 if m=='initialize':
  if @EXIT_INIT@: sys.exit(3)
  if @ERR_INIT@: refuse(i); continue
  reply(i,{'harness':'opencode','name':NAME,'capabilities':{'methods':@METHODS@,'concurrentReads':@CONC@,'runner':NAME}})
 elif m=='init':
  if @INIT_ERR@: refuse(i)
  else: reply(i,None)
 elif m=='sendMessage':
  time.sleep(@SEND_SLEEP@); reply(i,{'admission':'accepted','nativeInputMessageId':NAME+'-msg'})
 elif m=='createSession':
  if @DIE@: sys.exit(0)
  reply(i,{'id':'ses_'+NAME})
 else: reply(i,[NAME,i])
trace('closed')
"##;

/// A runner script named `name`; `tweaks` overrides the placeholders listed in DEFAULTS.
fn runner(name: &str, tweaks: &[(&str, &str)]) -> String {
    let mut script = RUNNER.replace("@NAME@", name);
    for (key, default) in DEFAULTS {
        let value = tweaks
            .iter()
            .rev()
            .find(|(k, _)| *k == key)
            .map_or(default, |(_, v)| *v);
        script = script.replace(key, value);
    }
    script
}

static COUNTER: AtomicUsize = AtomicUsize::new(0);

/// A private temp dir for one test, removed on drop.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("herder-replace-{}-{n}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Dir(dir)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }

    /// Writes a runner script and an executable of its own (a symlink to python3), so the two
    /// runners are told apart by `runner_executable`.
    fn runner(&self, name: &str, script: &str) -> (PathBuf, PathBuf) {
        let file = self.path(&format!("{name}.py"));
        fs::write(&file, script).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o700)).unwrap();
        let exe = self.path(name);
        symlink(fs::canonicalize("/usr/bin/python3").unwrap(), &exe).unwrap();
        (exe, file)
    }

    fn trace(&self) -> Vec<String> {
        fs::read_to_string(self.path("trace"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    fn saw(&self, line: &str) -> bool {
        self.trace().iter().any(|l| l == line)
    }

}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn open(dir: &Dir, exe: &Path, script: &Path, timeout: Duration, lazy: bool) -> AhapClient {
    let config = AhapConfig {
        instance_id: "node-a/profile-a".into(),
        harness: "opencode".into(),
        executable: exe.to_path_buf(),
        args: vec![script.to_string_lossy().into_owned()],
        cwd: dir.0.clone(),
        env: vec![("TRACE".into(), dir.path("trace").to_string_lossy().into_owned())],
        timeout,
    };
    if lazy {
        AhapClient::open_lazy_init(config)
    } else {
        AhapClient::open(config)
    }
    .unwrap()
}

fn launch(exe: &Path, script: &Path) -> RunnerLaunch {
    RunnerLaunch {
        executable: exe.to_path_buf(),
        args: vec![script.to_string_lossy().into_owned()],
    }
}

fn alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

fn pid_of(dir: &Dir, name: &str) -> i32 {
    dir.trace()
        .iter()
        .find_map(|l| l.strip_prefix(&format!("{name} start ")).map(|p| p.parse().unwrap()))
        .unwrap()
}

fn created(id: &str) -> Value {
    json!({ "id": format!("ses_{id}") })
}

const SEND: &str = r##"{"options":{"message":"hi","inputId":"k"}}"##;

#[test]
fn create_from_session_outlasts_reconciliation() {
    let dir = Dir::new();
    let script = runner("slow", &[])
        .replace("'runner':NAME", "'runner':NAME,'createFromSession':True")
        .replace("if False: sys.exit(0)", "time.sleep(0.2)");
    let (exe, path) = dir.runner("slow-py", &script);
    let client = open(&dir, &exe, &path, Duration::from_millis(150), false);
    assert_eq!(client.call("createSession", json!({})).unwrap(), created("slow"));
}

#[test]
fn after_the_swap_the_new_runner_answers_and_the_old_process_is_gone() {
    let dir = Dir::new();
    let (old_exe, old) = dir.runner("old-py", &runner("old", &[]));
    let (new_exe, new) = dir.runner("new-py", &runner("new", &[]));
    let client = open(&dir, &old_exe, &old, Duration::from_secs(5), false);
    assert_eq!(client.call("createSession", json!({})).unwrap(), created("old"));
    client
        .replace_runner(launch(&new_exe, &new), Duration::from_secs(5))
        .unwrap();
    assert_eq!(client.runner_executable(), new_exe);
    assert_eq!(client.capabilities()["runner"], json!("new"));
    assert_eq!(client.call("createSession", json!({})).unwrap(), created("new"));
    assert!(!alive(pid_of(&dir, "old")), "old runner process must be gone");
}

#[test]
fn a_send_in_flight_finishes_once_on_the_old_runner_then_the_new_one_serves() {
    let dir = Dir::new();
    let (old_exe, old) = dir.runner("old-py", &runner("old", &[("@SEND_SLEEP@", "1.5")]));
    let (new_exe, new) = dir.runner("new-py", &runner("new", &[]));
    let client = Arc::new(open(&dir, &old_exe, &old, Duration::from_secs(10), false));
    let send = {
        let client = client.clone();
        thread::spawn(move || client.call("sendMessage", json!(SEND)))
    };
    assert!(wait_until(Duration::from_secs(5), || dir.saw("old sendMessage")));
    client
        .replace_runner(launch(&new_exe, &new), Duration::from_secs(10))
        .unwrap();
    assert_eq!(
        send.join().unwrap().unwrap(),
        json!({"admission":"accepted","nativeInputMessageId":"old-msg"})
    );
    assert_eq!(client.call("createSession", json!({})).unwrap(), created("new"));
    let trace = dir.trace();
    assert_eq!(trace.iter().filter(|l| l.as_str() == "old sendMessage").count(), 1);
    assert!(!trace.iter().any(|l| l.as_str() == "new sendMessage"));
}

#[test]
fn a_new_runner_that_exits_or_refuses_initialize_leaves_the_old_one_serving() {
    for tweak in [("@EXIT_INIT@", "True"), ("@ERR_INIT@", "True")] {
        let dir = Dir::new();
        let (old_exe, old) = dir.runner("old-py", &runner("old", &[]));
        let (new_exe, new) = dir.runner("new-py", &runner("new", &[tweak]));
        let client = open(&dir, &old_exe, &old, Duration::from_secs(5), false);
        let error = client
            .replace_runner(launch(&new_exe, &new), Duration::from_secs(5))
            .unwrap_err();
        assert!(matches!(error, ReplaceError::Startup(_)), "{tweak:?}: {error:?}");
        assert_eq!(client.runner_executable(), old_exe, "{tweak:?}");
        assert_eq!(client.call("createSession", json!({})).unwrap(), created("old"));
    }
}

#[test]
fn a_new_runner_that_lost_a_method_is_incompatible_and_the_old_one_serves() {
    let dir = Dir::new();
    let (old_exe, old) = dir.runner("old-py", &runner("old", &[]));
    let lost = runner("new", &[("@METHODS@", "['init','createSession','listSessions']")]);
    let (new_exe, new) = dir.runner("new-py", &lost);
    let client = open(&dir, &old_exe, &old, Duration::from_secs(5), false);
    let error = client
        .replace_runner(launch(&new_exe, &new), Duration::from_secs(5))
        .unwrap_err();
    assert!(
        matches!(&error, ReplaceError::Incompatible(text) if text.contains("sendMessage")),
        "{error:?}"
    );
    assert_eq!(client.call("createSession", json!({})).unwrap(), created("old"));
}

#[test]
fn an_init_that_fails_on_the_new_runner_is_rolled_back_to_the_old_one() {
    let dir = Dir::new();
    let (old_exe, old) = dir.runner("old-py", &runner("old", &[]));
    let (new_exe, new) = dir.runner("new-py", &runner("new", &[("@INIT_ERR@", "True")]));
    let client = open(&dir, &old_exe, &old, Duration::from_secs(5), false);
    let error = client
        .replace_runner(launch(&new_exe, &new), Duration::from_secs(5))
        .unwrap_err();
    assert!(matches!(error, ReplaceError::RolledBack(_)), "{error:?}");
    assert_eq!(client.runner_executable(), old_exe);
    assert_eq!(client.call("createSession", json!({})).unwrap(), created("old"));
    assert!(dir.saw("new init"));
}

#[test]
fn the_old_runner_sees_eof_and_closes_before_the_new_one_is_initialised() {
    let dir = Dir::new();
    let (old_exe, old) = dir.runner("old-py", &runner("old", &[]));
    let (new_exe, new) = dir.runner("new-py", &runner("new", &[]));
    let client = open(&dir, &old_exe, &old, Duration::from_secs(5), false);
    client
        .replace_runner(launch(&new_exe, &new), Duration::from_secs(5))
        .unwrap();
    let trace = dir.trace();
    let closed = trace.iter().position(|l| l.as_str() == "old closed").expect("old closed");
    let first_init = trace.iter().position(|l| l.as_str() == "new init").expect("new init");
    assert!(closed < first_init, "{trace:?}");
}

#[test]
fn a_call_still_in_flight_when_patience_runs_out_finishes_on_the_old_runner() {
    let dir = Dir::new();
    let (old_exe, old) = dir.runner("old-py", &runner("old", &[("@SEND_SLEEP@", "2.0")]));
    let (new_exe, new) = dir.runner("new-py", &runner("new", &[]));
    let client = Arc::new(open(&dir, &old_exe, &old, Duration::from_secs(10), false));
    let send = {
        let client = client.clone();
        thread::spawn(move || client.call("sendMessage", json!(SEND)))
    };
    assert!(wait_until(Duration::from_secs(5), || dir.saw("old sendMessage")));
    let error = client
        .replace_runner(launch(&new_exe, &new), Duration::from_millis(200))
        .unwrap_err();
    assert!(matches!(error, ReplaceError::Busy), "{error:?}");
    assert_eq!(
        send.join().unwrap().unwrap(),
        json!({"admission":"accepted","nativeInputMessageId":"old-msg"})
    );
    assert_eq!(client.runner_executable(), old_exe);
    assert_eq!(client.call("createSession", json!({})).unwrap(), created("old"));
    // The new runner was started before the checkout (step 1) but never got a call, and the
    // refusal kills it.
    assert!(!dir.saw("new sendMessage") && !dir.saw("new init"));
    assert!(!alive(pid_of(&dir, "new")), "new runner must be killed after Busy");
}

#[test]
fn a_second_replacement_while_one_runs_is_busy() {
    let dir = Dir::new();
    let (old_exe, old) = dir.runner("old-py", &runner("old", &[("@SEND_SLEEP@", "1.0")]));
    let (new_exe, new) = dir.runner("new-py", &runner("new", &[]));
    let client = Arc::new(open(&dir, &old_exe, &old, Duration::from_secs(10), false));
    let send = {
        let client = client.clone();
        thread::spawn(move || client.call("sendMessage", json!(SEND)))
    };
    assert!(wait_until(Duration::from_secs(5), || dir.saw("old sendMessage")));
    let first = {
        let client = client.clone();
        let swap = launch(&new_exe, &new);
        thread::spawn(move || client.replace_runner(swap, Duration::from_secs(10)))
    };
    assert!(wait_until(Duration::from_secs(5), || client.replace_gate.try_lock().is_err()));
    let second = client.replace_runner(launch(&new_exe, &new), Duration::from_secs(1));
    assert!(matches!(second, Err(ReplaceError::Busy)), "{second:?}");
    assert!(send.join().unwrap().is_ok());
    first.join().unwrap().unwrap();
    assert_eq!(client.call("createSession", json!({})).unwrap(), created("new"));
}

#[test]
fn a_dead_old_runner_is_replaced_without_retiring_it() {
    let dir = Dir::new();
    let (old_exe, old) = dir.runner("old-py", &runner("old", &[("@DIE@", "True")]));
    let (new_exe, new) = dir.runner("new-py", &runner("new", &[]));
    let client = open(&dir, &old_exe, &old, Duration::from_secs(5), false);
    assert!(client.call("createSession", json!({})).is_err());
    client
        .replace_runner(launch(&new_exe, &new), Duration::from_secs(5))
        .unwrap();
    assert_eq!(client.call("createSession", json!({})).unwrap(), created("new"));
}

#[test]
fn reads_hammering_during_the_swap_are_never_refused() {
    let dir = Dir::new();
    let conc = [("@CONC@", "True")];
    let (old_exe, old) = dir.runner("old-py", &runner("old", &conc));
    let (new_exe, new) = dir.runner("new-py", &runner("new", &conc));
    let client = open(&dir, &old_exe, &old, Duration::from_secs(5), false);
    let stop = AtomicBool::new(false);
    let failures = Mutex::new(Vec::new());
    let swapped = thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while !stop.load(Ordering::SeqCst) {
                    if let Err(error) = client.call("listSessions", json!({})) {
                        failures.lock().unwrap().push(format!("{error:?}"));
                    }
                }
            });
        }
        let swapped = client.replace_runner(launch(&new_exe, &new), Duration::from_secs(5));
        stop.store(true, Ordering::SeqCst);
        swapped
    });
    swapped.unwrap();
    let failures = failures.into_inner().unwrap();
    assert!(failures.is_empty(), "{} reads refused, first: {:?}", failures.len(), failures.first());
    assert!(dir.saw("new listSessions"));
}

/// A runner has a HOME of its own (`code_home`), so it finds herder's mail and settings only when told where they are.
#[test]
fn a_runner_with_its_own_home_reads_the_mail_and_settings_of_herder() {
    use crate::{application::coordination::channel_store::ChannelStore, workflows::autopilot::settings};
    let dir = Dir::new();
    let script = runner("a", &[]).replace(
        "trace('start '",
        "for k in ('AGENT_HERDER_CHANNEL_DIR','AGENT_HERDER_RUNTIME_SETTINGS_PATH'):trace(k+'='+os.environ.get(k,''))\ntrace('start '",
    );
    let (exe, file) = dir.runner("a", &script);
    drop(open(&dir, &exe, &file, Duration::from_secs(10), false));
    let mail = ChannelStore::from_env().unwrap();
    let document = settings::document_path().unwrap();
    for line in [
        format!("a AGENT_HERDER_CHANNEL_DIR={}", mail.root().display()),
        format!("a AGENT_HERDER_RUNTIME_SETTINGS_PATH={}", document.display()),
    ] {
        assert!(dir.saw(&line), "{line} not in {:?}", dir.trace());
    }
}
