use super::*;

pub(super) struct Wire {
    pub(super) child: Child,
    pub(super) input: Option<ChildStdin>,
    pub(super) output: Receiver<Value>,
    pub(super) stderr: PathBuf,
    pub(super) sequence: u64,
    pub(super) task_capable: bool,
    /// Longest wait for one reply; the caller raises it for a slow adapter.
    pub(super) timeout: Duration,
}

impl Wire {
    pub(super) fn open(profile: &Path) -> Self {
        Self::open_many(&[profile])
    }

    pub(super) fn ordinary(profile: &Path) -> Self {
        Self::ordinary_many(&[profile])
    }

    pub(super) fn ordinary_many(profiles: &[&Path]) -> Self {
        let mut wire = Self::open_many(profiles);
        wire.task_capable = false;
        wire
    }

    pub(super) fn open_many(profiles: &[&Path]) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_herder_native_stdio"));
        for profile in profiles {
            command.arg("--trusted-owner-profile").arg(profile);
        }
        Self::spawn(&mut command, profiles[0])
    }

    pub(super) fn spawn(command: &mut Command, path: &Path) -> Self {
        let stderr = path.with_extension(format!(
            "{}.stderr",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let log = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&stderr)
            .unwrap();
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                let Ok(line) = line else { break };
                let Ok(value) = serde_json::from_str(&line) else {
                    break;
                };
                if sender.send(value).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            input: Some(input),
            output: receiver,
            stderr,
            sequence: 0,
            task_capable: true,
            timeout: Duration::from_secs(15),
        }
    }

    pub(super) fn rpc(&mut self, method: &str, mut params: Value) -> Value {
        self.sequence += 1;
        params["_meta"] = json!({
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":if self.task_capable {
                json!({"extensions":{"io.modelcontextprotocol/tasks":{}}})
            } else { json!({}) },
            "io.modelcontextprotocol/clientInfo":{"name":"registration-test","version":"1"},
            "principal":"spoofed-client-principal","session_ref":"spoofed-client-session"
        });
        let request = json!({"jsonrpc":"2.0","id":self.sequence,"method":method,"params":params});
        let input = self.input.as_mut().unwrap();
        writeln!(input, "{request}").unwrap();
        input.flush().unwrap();
        loop {
            let response = self
                .output
                .recv_timeout(self.timeout)
                .unwrap_or_else(|error| {
                    panic!(
                        "wire response: {error}; stderr: {}",
                        fs::read_to_string(&self.stderr).unwrap_or_default()
                    )
                });
            if response.get("id").is_none() {
                continue;
            }
            assert_eq!(response["id"], self.sequence, "{response}");
            return response;
        }
    }

    pub(super) fn call(&mut self, name: &str, args: Value) -> Value {
        self.rpc("tools/call", json!({"name":name,"arguments":args}))
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        drop(self.input.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) fn content(response: &Value) -> &Value {
    assert!(response.get("error").is_none(), "{response}");
    assert_ne!(response["result"]["isError"], true, "{response}");
    &response["result"]["structuredContent"]
}

pub(super) fn expect_error(response: &Value) {
    assert!(
        response.get("error").is_some() || response["result"]["isError"] == true,
        "{response}"
    );
}

pub(super) fn files() -> Value {
    json!([
        {"name":"note.txt","mime_type":"text/plain","data_base64":"cHJpdmF0ZS10ZXN0LWF0dGFjaG1lbnQ="},
        {"name":"raw.bin","mime_type":"application/octet-stream","data_base64":"AP8="}
    ])
}

pub(super) fn task_id(response: &Value) -> &str {
    response["result"]["taskId"]
        .as_str()
        .unwrap_or_else(|| panic!("expected a task: {response}"))
}

pub(super) fn task_body(client: &mut Wire, task: &str) -> Value {
    let response = client.rpc("tasks/get", json!({"taskId":task}));
    assert_eq!(response["result"]["status"], "completed", "{response}");
    response["result"]["result"]["structuredContent"].clone()
}
