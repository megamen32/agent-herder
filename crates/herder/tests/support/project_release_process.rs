//! Child-process helpers of the release bridge fixture: a one-shot JSON call
//! and a long-lived guard process. Effects only; no decisions.
use super::*;

/// `fs::copy` keeps a writable fd on the new file inside this process. A test
/// thread forked meanwhile inherits it until exec, and spawning the copy then
/// fails with ETXTBSY. `cp` writes in its own process, so no writer survives here.
pub(super) fn copy_binary(to: &Path) {
    let status = Command::new("cp")
        .arg("--")
        .arg(binary())
        .arg(to)
        .status()
        .unwrap();
    assert!(status.success(), "cp of the bridge binary failed: {status}");
}

pub(super) fn call(executable: &Path, config: &Path, request: Value) -> Value {
    let token = request["token"].as_str().map(str::to_owned);
    let mut child = Command::new(executable)
        .env("HERDER_LEASE_DIR", config.parent().unwrap().join("leases"))
        .args(["--config"])
        .arg(config)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    serde_json::to_writer(&mut stdin, &request).unwrap();
    stdin.write_all(b"\n").unwrap();
    drop(stdin);
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success(),
        "bridge process failed: {:?}",
        result.status
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    if let Some(line) = stderr::first_violation(&stderr, token.as_deref()) {
        panic!(
            "bridge must not echo proof into diagnostics: stderr line {line} is not an advisory warning"
        );
    }
    serde_json::from_slice(&result.stdout).unwrap()
}
pub(super) struct GuardProcess {
    pub(super) child: Child,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
}
impl GuardProcess {
    pub(super) fn start(executable: &Path, config: &Path) -> Self {
        let mut child = Command::new(executable)
            .env("HERDER_LEASE_DIR", config.parent().unwrap().join("leases"))
            .arg("--config")
            .arg(config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
        }
    }
    pub(super) fn send(&mut self, request: Value) -> Value {
        let stdin = self.input.as_mut().unwrap();
        serde_json::to_writer(&mut *stdin, &request).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        assert!(
            self.output.read_line(&mut line).unwrap() > 0,
            "guard closed unexpectedly"
        );
        serde_json::from_str(&line).unwrap()
    }
    pub(super) fn eof(&mut self) {
        self.input.take();
        assert!(self.child.wait().unwrap().success());
    }
    pub(super) fn crash(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }
}
impl Drop for GuardProcess {
    fn drop(&mut self) {
        self.input.take();
        if self.child.try_wait().unwrap_or(None).is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
