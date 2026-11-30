//! A single selected newline JSON-RPC child. Protocol diagnostics stay local.
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};
pub struct Rpc {
    child: Child,
    input: ChildStdin,
    output: mpsc::Receiver<Value>,
    sequence: u64,
    timeout: Duration,
}
impl Drop for Rpc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
impl Rpc {
    pub fn open(mut cmd: Command, timeout: Duration) -> Result<Self, ()> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| ())?;
        let stdout = child.stdout.take().ok_or(())?;
        let input = child.stdin.take().ok_or(())?;
        let (tx, output) = mpsc::sync_channel(64);
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Ok(message) = serde_json::from_str(&line)
                    && tx.send(message).is_err()
                {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            output,
            sequence: 0,
            timeout,
        })
    }
    fn write(&mut self, frame: Value) -> Result<(), ()> {
        writeln!(self.input, "{frame}")
            .and_then(|_| self.input.flush())
            .map_err(|_| ())
    }
    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), ()> {
        self.write(json!({"jsonrpc":"2.0","method":method,"params":params}))
    }
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        mut observe: impl FnMut(&Value),
    ) -> Result<Value, ()> {
        self.sequence += 1;
        let id = self.sequence;
        let deadline = Instant::now() + self.timeout;
        self.write(json!({"jsonrpc":"2.0","method":method,"params":params,"id":id}))?;
        loop {
            let remaining = deadline.checked_duration_since(Instant::now()).ok_or(())?;
            let frame = self.output.recv_timeout(remaining).map_err(|_| ())?;
            if frame["jsonrpc"] != "2.0" {
                return Err(());
            }
            if frame.get("method").is_some() {
                if let Some(request) = frame.get("id") {
                    self.write(json!({"jsonrpc":"2.0","id":request,"error":{"code":-32601,"message":"unsupported client capability"}}))?;
                } else {
                    observe(&frame);
                }
            } else if frame["id"] == id {
                return frame.get("result").cloned().ok_or(());
            }
        }
    }
}
