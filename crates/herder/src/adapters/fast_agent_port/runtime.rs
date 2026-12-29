use super::*;
#[cfg(unix)]
use sha2::{Digest, Sha256};
#[cfg(unix)]
use std::io::{Read, Seek, Write};
#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(unix)]
use std::process::{Child, Command, Stdio};
use std::{sync::mpsc, thread};
#[cfg(unix)]
use std::time::{Duration, Instant};

// The existing bounded native supervisor is Unix-specific: prlimit,
// private temporary script, process group and no child-only cancellation.
// A Windows read-only adapter must not advertise this execution capability.
pub(super) const fn local_execution_supported()->bool{cfg!(unix)}
#[cfg(not(unix))]
pub(super) const LOCAL_EXECUTION_UNAVAILABLE:Fault=Fault{
    code:-32000,message:"Fast Agent local execution unavailable: bounded native supervisor and private write scope unverified",data:None
};

#[cfg(unix)]
const SCRIPT: &str = r#"import json,sys
from pathlib import Path
from fast_agent.session.session_manager import SessionManager
home,cwd,name,model,recovery=sys.argv[1:]
manager=SessionManager(cwd=Path(cwd),home_override=home)
s=manager.create_session(name=name,metadata={'title':name,'model':model,'cwd':cwd,'healthRecovery':recovery=='true','herderManaged':True})
sid=getattr(s,'session_id',None) or s.info.name
if hasattr(manager,'close'): manager.close()
print(json.dumps({'id':sid}),flush=True)
"#;
#[cfg(any(unix,test))]
fn interpreter(line: &str) -> Option<&str> {
    line.lines().next()?.strip_prefix("#!").filter(|p| p.starts_with('/') && !p.contains(char::is_whitespace))
}
#[cfg(any(unix,test))]
fn allowed(o: &Value, keys: &str) -> bool {
    o.as_object().is_some_and(|m| m.keys().all(|k| keys.split_whitespace().any(|a| a == k)))
}
pub(super) fn explanation(raw: &str) -> String {
    let safe = crate::application::provider_failure::describe(&json!(raw));
    safe["message"].as_str().filter(|s| !s.is_empty()).unwrap_or("Fast Agent delivery failed").into()
}
#[cfg(any(unix,test))]
fn route(model: &str, recovery: bool) -> Vec<String> {
    let mut args = vec![];
    let direct = model.starts_with("anthropic.MiniMax-");
    if direct || recovery {
        args.extend(["--shell".into(), "--timeout".into(), "300".into()])
    }
    if !model.is_empty() {
        args.extend(["--model".into(), if direct { model.replacen("anthropic.", "anthropic.minimax/", 1) } else { model.into() }])
    }
    args
}
pub(super) struct Job(mpsc::Sender<()>, Option<thread::JoinHandle<bool>>);
impl Job {
    pub(super) fn finished(&self) -> bool {
        self.1.as_ref().unwrap().is_finished()
    }
}
impl Drop for Job {
    fn drop(&mut self) {
        let _ = self.0.send(());
        if let Some(t) = self.1.take() {
            let _ = t.join();
        }
    }
}
#[cfg(unix)]
fn wait(mut child: Child, seconds: u64, cancel: mpsc::Receiver<()>) -> bool {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return s.success(),
            Ok(None) if Instant::now() < deadline && cancel.recv_timeout(Duration::from_millis(25)).is_err() => continue,
            _ => {
                // This child leads a private process group and has not been reaped.
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGKILL);
                }
                let _ = child.wait();
                return false;
            }
        }
    }
}
#[cfg(unix)]
impl State {
    fn command(&self, program: &Path, cwd: &Path) -> io::Result<Command> {
        if self.jobs.len() >= 4 {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let mut cmd = Command::new("/usr/bin/prlimit");
        cmd.args(["--cpu=300", "--as=805306368", "--nofile=256", "--fsize=67108864", "--"])
            .arg(program)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.home)
            .env("FAST_AGENT_HOME", &self.home)
            .current_dir(cwd)
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(cmd)
    }
    fn capture(&self, cmd: &mut Command, seconds: u64) -> io::Result<Value> {
        let out = tempfile::tempfile_in(&self.home)?;
        let (_tx, rx) = mpsc::channel();
        if !wait(cmd.stdout(out.try_clone()?).spawn()?, seconds, rx) || out.metadata()?.len() > 1048576 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        (&out).rewind()?;
        Ok(serde_json::from_reader(out)?)
    }
    pub(super) fn presets(&self) -> Option<Value> {
        let mut cmd = self.command(self.bin.as_ref()?, &self.home).ok()?;
        self.capture(cmd.args(["model", "presets", "--json", "--home"]).arg(&self.home).env("COLUMNS", "5000").env("NO_COLOR", "1"), 3).ok()
    }
    pub(super) fn create(&self, o: &Value) -> Result<Value, Fault> {
        if !allowed(o, "name cwd model healthRecovery") || o["name"].as_str().is_none_or(|n| n.len() > 240) {
            return Err(FAILED);
        }
        let bin = self.bin.as_ref().ok_or(FAILED)?;
        let entry = fs::read_to_string(bin).map_err(|_| FAILED)?;
        let python = interpreter(&entry).ok_or(FAILED)?;
        let cwd = o["cwd"].as_str().ok_or(FAILED)?;
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).tempdir_in(&self.home).map_err(|_| FAILED)?;
        let hash: String = Sha256::digest(SCRIPT).iter().map(|b| format!("{b:02x}")).collect();
        let script = dir.path().join(format!("fast-agent-create-session-{hash}.py"));
        fs::File::create_new(&script).and_then(|mut f| f.write_all(SCRIPT.as_bytes())).map_err(|_| FAILED)?;
        let mut cmd = self.command(Path::new(python), Path::new(cwd)).map_err(|_| FAILED)?;
        cmd.arg("-I").arg(script).arg(&self.home).args([
            cwd,
            o["name"].as_str().unwrap(),
            o["model"].as_str().unwrap_or(""),
            if o["healthRecovery"] == true { "true" } else { "false" },
        ]);
        let result = self.capture(&mut cmd, 15).map_err(|_| FAILED)?;
        let (row, _) = self.rows(Some(result["id"].as_str().ok_or(FAILED)?))?.pop().ok_or(FAILED)?;
        (row["meta"]["readOnly"] == false).then_some(row).ok_or(FAILED)
    }
    pub(super) fn send(&mut self, id: &str, row: &Value, o: &Value) -> Result<Value, Fault> {
        if self.jobs.contains_key(id) || !allowed(o, "message queue inputId origin") {
            return Ok(json!({"ok":false,"error":"Busy or unsupported options"}));
        }
        let cwd = row["cwd"].as_str().ok_or(FAILED)?;
        let model = row["model"].as_str().unwrap_or_default();
        let mut cmd = self.command(self.bin.as_ref().ok_or(FAILED)?, Path::new(cwd)).map_err(|_| FAILED)?;
        cmd.args(["go", "--home"])
            .arg(&self.home)
            .args(["--workspace", cwd, "--resume", id, "--message", o["message"].as_str().ok_or(FAILED)?, "--quiet"])
            .args(route(model, row["meta"]["healthRecovery"] == true));
        if model.starts_with("anthropic.MiniMax-") {
            let var = |k: &str| env::var_os(k).filter(|s| !s.is_empty()).ok_or(FAILED);
            cmd.args(["--name", "herder_minimax", "--config-path"])
                .arg(var("FAST_AGENT_MINIMAX_CONFIG")?)
                .arg("--agent-cards")
                .arg(var("FAST_AGENT_MINIMAX_CARD")?)
                .env("ANTHROPIC_API_KEY", var("OMNIROUTE_API_KEY")?)
                .env("ANTHROPIC_BASE_URL", env::var("AGENT_HERDER_OMNIROUTE_BASE_URL").unwrap_or("http://127.0.0.1:20128".into()));
        }
        let dir = self.home.join(row["meta"]["sessionDirectory"].as_str().ok_or(FAILED)?);
        let receipt = dir.join("herder-execution.json");
        let lock = fs::File::open(&dir).map_err(|_| FAILED)?;
        lock.try_lock().map_err(|_| FAILED)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&dir).map_err(|_| FAILED)?;
        let mut errors = tempfile::tempfile_in(&dir).map_err(|_| FAILED)?;
        let child = cmd.stderr(errors.try_clone().map_err(|_| FAILED)?).spawn().map_err(|_| FAILED)?;
        let (tx, rx) = mpsc::channel();
        let finish = move || {
            let ok = wait(child, 300, rx);
            let mut result = json!({"ok":ok,"running":false});
            if !ok {
                let mut detail = String::new();
                let _ = errors.rewind().and_then(|_| errors.take(4096).read_to_string(&mut detail));
                for key in ["MINIMAX_API_KEY", "OMNIROUTE_API_KEY", "ANTHROPIC_API_KEY"] {
                    if let Some(s) = env::var(key).ok().filter(|s| !s.is_empty()) {
                        detail = detail.replace(&s, "<redacted>")
                    }
                }
                result["error"] = json!(explanation(&detail));
            }
            let saved = write!(tmp, "{result}").is_ok() && tmp.persist(receipt).is_ok();
            drop(lock);
            ok && saved
        };
        if o["queue"] == true {
            self.jobs.insert(id.into(), Job(tx, Some(thread::spawn(finish))));
            Ok(json!({"ok":true,"admitted":true,"pending":true}))
        } else {
            Ok(json!({"ok":finish()}))
        }
    }
}

#[cfg(not(unix))]
impl State {
    // Config-backed model list remains available. No unsupported native
    // process is started even if a stale profile still supplies FAST_AGENT_BIN.
    pub(super) fn presets(&self)->Option<Value>{None}
    pub(super) fn create(&self,_:&Value)->Result<Value,Fault>{Err(LOCAL_EXECUTION_UNAVAILABLE)}
    pub(super) fn send(&mut self,_:&str,_:&Value,_:&Value)->Result<Value,Fault>{Err(LOCAL_EXECUTION_UNAVAILABLE)}
}

#[test]
fn script_and_delivery_policy() {
    assert_eq!(interpreter("#!/venv/python\nprint()"), Some("/venv/python"));
    for bad in ["#!/bin/env python", "#!python", "#!/bin/sh -c"] {
        assert!(interpreter(bad).is_none())
    }
    assert!(allowed(&json!({"message":"hi"}), "message queue"));
    assert!(!allowed(&json!({"steer":true}), "message queue"));
    assert_eq!(route("anthropic.MiniMax-M3", false), ["--shell", "--timeout", "300", "--model", "anthropic.minimax/MiniMax-M3"]);
    assert_eq!(route("passthrough", false), ["--model", "passthrough"]);
    assert!(!explanation("401 Bearer private").contains("private"));
}
