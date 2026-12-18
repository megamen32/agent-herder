use super::*;

pub(super) trait RemoteTransport {
    fn call(
        &mut self,
        executor: &RemoteExecutorConfig,
        request: &RemoteRequest,
    ) -> io::Result<RemoteResponse>;
}
pub(super) struct FleetBridge;
impl RemoteTransport for FleetBridge {
    fn call(
        &mut self,
        executor: &RemoteExecutorConfig,
        request: &RemoteRequest,
    ) -> io::Result<RemoteResponse> {
        executor.verify_local_transport()?;
        let input = serde_json::to_vec(
            &serde_json::json!({"version":1,"transport":executor.transport,
            "worker":executor.worker,"endpoint_config":executor.endpoint_config,
            "endpoint_config_sha256":executor.endpoint_config_sha256,"request":request}),
        )
        .map_err(io::Error::other)?;
        if input.len() > 65_536 {
            return Err(invalid("remote_request_limit"));
        }
        let mut command = Command::new(&executor.transport.node_binary);
        command.arg(&executor.transport.bridge).env_clear();
        let bytes = bounded_bridge_io(command, &input, Duration::from_secs(20))?;
        serde_json::from_slice(&bytes).map_err(|_| invalid("remote_response_invalid"))
    }
}

/// Pipe EOF is not a completion requirement: an unexpected descendant may
/// retain the descriptor. All reads/writes are nonblocking and bounded; every
/// early error owns and terminates the original child without a blocking join.
pub(super) fn bounded_bridge_io(
    mut command: Command,
    input: &[u8],
    timeout: Duration,
) -> io::Result<Vec<u8>> {
    use std::os::fd::AsRawFd;
    struct OwnedChild(Option<std::process::Child>);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            if let Some(mut child) = self.0.take() {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return;
                }
                let _ = child.kill();
                let _ = std::thread::Builder::new()
                    .name("herder-remote-bridge-reaper".into())
                    .spawn(move || {
                        let _ = child.wait();
                    });
            }
        }
    }
    fn nonblocking(fd: i32) -> io::Result<()> {
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    let mut child = OwnedChild(Some(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?,
    ));
    let process = child.0.as_mut().expect("owned child");
    let mut stdin = process.stdin.take();
    let mut stdout = process
        .stdout
        .take()
        .ok_or_else(|| invalid("remote_transport_unavailable"))?;
    nonblocking(
        stdin
            .as_ref()
            .ok_or_else(|| invalid("remote_transport_unavailable"))?
            .as_raw_fd(),
    )?;
    nonblocking(stdout.as_raw_fd())?;
    let until = Instant::now() + timeout;
    let mut written = 0;
    let mut output = Vec::new();
    loop {
        if let Some(stream) = stdin.as_mut() {
            match stream.write(&input[written..]) {
                Ok(n) => written += n,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) => {}
                Err(_) => return Err(invalid("remote_transport_unavailable")),
            }
            if written == input.len() {
                stdin = None;
            }
        }
        let mut buffer = [0u8; 8192];
        loop {
            match stdout.read(&mut buffer) {
                Ok(0) => break,
                Ok(n) => {
                    output.extend_from_slice(&buffer[..n]);
                    if output.len() > 131_072 {
                        return Err(invalid("remote_response_limit"));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(_) => return Err(invalid("remote_transport_unavailable")),
            }
        }
        if let Some(status) = process.try_wait()? {
            if !status.success() || written != input.len() {
                return Err(invalid("remote_transport_unavailable"));
            }
            // Drain bytes already available after exit, but do not wait for EOF.
            loop {
                match stdout.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        output.extend_from_slice(&buffer[..n]);
                        if output.len() > 131_072 {
                            return Err(invalid("remote_response_limit"));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(_) => return Err(invalid("remote_transport_unavailable")),
                }
            }
            return Ok(output);
        }
        if Instant::now() >= until {
            return Err(invalid("remote_transport_timeout"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}
