use super::*;

impl CodexConnection {
    /// Start the official CLI for the selected instance, using its configured
    /// shared socket or a private stdio app-server.
    pub fn open(instance: CodexInstance) -> Result<Self, OpenError> {
        Self::open_with_deadline(instance, None)
    }

    #[cfg(unix)]
    pub(in crate::adapters::codex) fn open_with_deadline(
        instance: CodexInstance,
        deadline: Option<Instant>,
    ) -> Result<Self, OpenError> {
        if instance.instance_id.trim().is_empty() {
            return Err(OpenError::EmptyInstanceId);
        }
        if !instance.executable.is_absolute() {
            return Err(OpenError::ExecutableNotAbsolute(instance.executable));
        }
        require_directory("CODEX_HOME", &instance.code_home)?;
        require_directory("working directory", &instance.cwd)?;

        let path = env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin"));
        let auth_token = env::var_os("OPENCODEX_API_AUTH_TOKEN");
        let mut command = Command::new(&instance.executable);
        command
            .arg("app-server")
            .current_dir(&instance.cwd)
            .env_clear()
            .env("PATH", path)
            .env("HOME", &instance.code_home)
            .env("CODEX_HOME", &instance.code_home)
            .stderr(Stdio::null());
        if let Some(auth_token) = auth_token {
            command.env("OPENCODEX_API_AUTH_TOKEN", auth_token);
        }

        let proxy_stream = if let Some(path) = &instance.socket_path {
            let socket = resolve_socket(path, unsafe { libc::geteuid() }).map_err(|source| {
                OpenError::Socket {
                    path: path.clone(),
                    source,
                }
            })?;
            // The CLI relays raw bytes. A socket pair provides one duplex
            // WebSocket stream across the proxy's stdin and stdout.
            let (client, proxy) = UnixStream::pair().map_err(OpenError::Proxy)?;
            let proxy_input = proxy.try_clone().map_err(OpenError::Proxy)?;
            command
                .args(["proxy", "--sock"])
                .arg(socket)
                .stdin(OwnedFd::from(proxy_input))
                .stdout(OwnedFd::from(proxy));
            Some(client)
        } else {
            command
                .arg("--stdio")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped());
            None
        };

        Self::spawn(instance, command, proxy_stream, deadline)
    }

    #[cfg(windows)]
    pub(in crate::adapters::codex) fn open_with_deadline(
        _instance: CodexInstance,
        _deadline: Option<Instant>,
    ) -> Result<Self, OpenError> {
        // Neither the Unix socket ACL/peer proof nor anonymous blocking
        // stdio + Child::kill is an equivalent Windows owner transport.
        // Do not spawn an app-server, silently fall back to another profile,
        // or advertise direct reads until the owned JobObject launcher can
        // supply private overlapped handles and explicit cwd/environment.
        Err(OpenError::Spawn(io::Error::new(io::ErrorKind::Unsupported,
            "Windows Codex app-server owner transport is not yet available")))
    }

    #[cfg(target_os = "linux")]
    pub(in crate::adapters::codex) fn spawn_isolated_stdio(
        instance: CodexInstance,
        mut command: Command,
    ) -> Result<Self, OpenError> {
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        Self::spawn(instance, command, None, None)
    }

    #[cfg(unix)]
    pub(super) fn spawn(
        instance: CodexInstance,
        mut command: Command,
        proxy_stream: Option<UnixStream>,
        deadline: Option<Instant>,
    ) -> Result<Self, OpenError> {
        let mut child = command.spawn().map_err(OpenError::Spawn)?;
        drop(command);
        let (incoming_tx, incoming) = mpsc::channel();
        let outgoing = match proxy_stream {
            Some(stream) => start_proxy(stream, incoming_tx, deadline),
            None => start_stdio(&mut child, incoming_tx),
        };
        let outgoing = match outgoing {
            Ok(outgoing) => outgoing,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };

        Ok(Self {
            instance_id: instance.instance_id,
            code_home: instance.code_home,
            child,
            outgoing: Some(outgoing),
            incoming,
            next_request_id: 1,
            notifications: Vec::new(),
            user_input: super::user_input::Inbox::new(),
        })
    }

    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    pub fn code_home(&self) -> &Path {
        &self.code_home
    }

    pub fn process_id(&self) -> u32 {
        self.child.id()
    }

    /// Send a one-way app-server notification such as `initialized`.
    pub fn notify(&mut self, method: &str, params: Value) -> Result<(), RpcError> {
        self.notify_with_deadline(method, params, None)
    }

    pub(in crate::adapters::codex) fn notify_with_deadline(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<Instant>,
    ) -> Result<(), RpcError> {
        if self.child.try_wait().map_err(RpcError::Process)?.is_some() {
            return Err(RpcError::NotRunning);
        }
        let notification = serde_json::to_string(&json!({
            "method": method,
            "params": params,
        }))
        .map_err(RpcError::Encode)?;
        self.send(notification, deadline, |source| {
            RpcError::NotificationWrite {
                method: method.to_owned(),
                source,
            }
        })
    }

    /// Send one request and return only the response with this request's ID.
    /// A timeout or write failure is never retried; callers reconcile the
    /// native effect before deciding what to do next.
    pub fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, RpcError> {
        let deadline = Instant::now()
            .checked_add(timeout)
            .unwrap_or_else(Instant::now);
        if self.child.try_wait().map_err(RpcError::Process)?.is_some() {
            return Err(RpcError::NotRunning);
        }
        let request_id = self.next_request_id;
        self.next_request_id = self
            .next_request_id
            .checked_add(1)
            .ok_or(RpcError::RequestIdExhausted)?;
        let request = serde_json::to_string(&json!({
            "id": request_id,
            "method": method,
            "params": params,
        }))
        .map_err(RpcError::Encode)?;
        self.send(request, Some(deadline), |source| RpcError::Write {
            request_id,
            source,
        })?;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(RpcError::Timeout { request_id });
            }
            match classify_rpc_completion(request_id, self.incoming.recv_timeout(remaining)) {
                RpcDecision::Complete(result) => return result,
                RpcDecision::TransportLost(error) => {
                    self.outgoing.take();
                    self.user_input.disable();
                    return Err(error);
                }
                RpcDecision::Notification(response) => self.remember_notification(response),
                // Late or unrelated responses cannot satisfy this request.
                RpcDecision::Discard => {}
            }
        }
    }

    pub(in crate::adapters::codex) fn discard_thread_settings_notifications(&mut self, thread: &str) {
        self.notifications.retain(|v| !is_settings_event(v, thread));
    }

    pub(in crate::adapters::codex) fn wait_thread_settings(
        &mut self,
        thread: &str,
        timeout: Duration,
    ) -> Option<Value> {
        self.wait_notification(timeout, |message| is_settings_event(message, thread))
    }

    pub(in crate::adapters::codex) fn wait_notification(
        &mut self,
        timeout: Duration,
        matches: impl Fn(&Value) -> bool,
    ) -> Option<Value> {
        if let Some(index) = self.notifications.iter().rposition(&matches) {
            return Some(self.notifications.remove(index));
        }
        let deadline = Instant::now() + timeout;
        while let Ok(Ok(message)) = self
            .incoming
            .recv_timeout(deadline.checked_duration_since(Instant::now())?)
        {
            if matches(&message) {
                self.user_input.observe(&message);
                return Some(message);
            }
            if message.get("method").is_some() {
                self.remember_notification(message);
            }
        }
        None
    }

    pub fn take_notifications(&mut self) -> Vec<Value> {
        std::mem::take(&mut self.notifications)
    }

    /// Page `model/list` until `model` is listed and not hidden. `Ok(None)`
    /// means the whole catalog was read and does not list it.
    pub(in crate::adapters::codex) fn listed_model(
        &mut self,
        model: &str,
        mut remaining: impl FnMut() -> Duration,
    ) -> Result<Option<Value>, RpcError> {
        let mut cursor = Value::Null;
        let mut seen = std::collections::HashSet::new();
        loop {
            let page = self.request(
                "model/list",
                json!({"cursor":cursor,"limit":100}),
                remaining(),
            )?;
            let invalid = || RpcError::MalformedResponse {
                request_id: 0,
                reason: "model/list page is invalid".into(),
            };
            let rows = page["data"].as_array().ok_or_else(invalid)?;
            if let Some(row) = rows.iter().find(|row| {
                row["hidden"] != true
                    && [row["model"].as_str(), row["id"].as_str()].contains(&Some(model))
            }) {
                return Ok(Some(row.clone()));
            }
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                return Ok(None);
            }
            let Some(next) = cursor.as_str().filter(|next| !next.is_empty()) else {
                return Err(invalid());
            };
            if seen.len() >= 128 || !seen.insert(next.to_owned()) {
                return Err(invalid());
            }
        }
    }

    pub fn try_wait(&mut self) -> io::Result<Option<std::process::ExitStatus>> {
        self.child.try_wait()
    }

    pub(in crate::adapters::codex) fn unavailable(&mut self) -> bool {
        #[cfg(unix)]
        let transport_unavailable = self.outgoing.as_ref().is_none_or(
            |outgoing| matches!(outgoing, Outgoing::Proxy(writes) if writes.is_closed()),
        );
        #[cfg(windows)]
        let transport_unavailable = self.outgoing.is_none();
        transport_unavailable || matches!(self.child.try_wait(), Ok(Some(_)))
    }

    pub(super) fn send(
        &mut self,
        text: String,
        deadline: Option<Instant>,
        error: impl FnOnce(io::Error) -> RpcError,
    ) -> Result<(), RpcError> {
        let outgoing = self.outgoing.as_mut().ok_or(RpcError::NotRunning)?;
        outgoing.send(text, deadline).map_err(|source| {
            // A partial write cannot safely share a stream with a later request.
            self.outgoing.take();
            error(source)
        })
    }
}

#[cfg(all(test, windows))]
mod windows_open_tests {
    use super::*;
    #[test]
    fn incomplete_native_owner_transport_does_not_invoke_cli_or_unix_proxy() {
        let instance = CodexInstance {
            instance_id: "fixture".into(),
            executable: PathBuf::from(r"C:\missing\do-not-launch.exe"),
            code_home: PathBuf::from(r"C:\missing\no-profile"),
            cwd: PathBuf::from(r"C:\missing\no-directory"),
            socket_path: Some(PathBuf::from(r"C:\missing\no-socket")),
        };
        assert!(matches!(CodexConnection::open(instance), Err(OpenError::Spawn(e))
            if e.kind() == io::ErrorKind::Unsupported));
    }
}
