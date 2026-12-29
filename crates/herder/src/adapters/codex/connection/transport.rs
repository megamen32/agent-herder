use super::*;

pub(super) fn start_stdio(
    child: &mut Child,
    incoming: mpsc::Sender<Result<Value, IncomingError>>,
) -> Result<Outgoing, OpenError> {
    let stdin = child
        .stdin
        .take()
        .ok_or(OpenError::PipeUnavailable("stdin"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or(OpenError::PipeUnavailable("stdout"))?;
    thread::Builder::new()
        .name("codex-app-server-rpc-reader".to_owned())
        .spawn(move || read_responses(stdout, incoming))
        .map_err(OpenError::Spawn)?;
    Ok(Outgoing::Stdio(stdin))
}

pub(super) fn start_proxy(
    stream: UnixStream,
    incoming: mpsc::Sender<Result<Value, IncomingError>>,
    deadline: Option<Instant>,
) -> Result<Outgoing, OpenError> {
    stream.set_nonblocking(true).map_err(OpenError::Proxy)?;
    let proxy_deadline = Instant::now() + PROXY_TIMEOUT;
    let deadline = deadline.unwrap_or(proxy_deadline).min(proxy_deadline);
    let (ready, connected) = mpsc::channel();
    let (outgoing, writes) = async_mpsc::channel(1);
    thread::Builder::new()
        .name("codex-app-server-proxy".to_owned())
        .spawn(move || {
            let result = (|| {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()?;
                let websocket = runtime.block_on(async {
                    let stream = tokio::net::UnixStream::from_std(stream)?;
                    let (websocket, _) = tokio::time::timeout_at(
                        deadline.into(),
                        tokio_tungstenite::client_async("ws://localhost/rpc", stream),
                    )
                    .await
                    .map_err(|_| proxy_timeout())?
                    .map_err(io::Error::other)?;
                    Ok::<_, io::Error>(websocket)
                })?;
                if ready.send(Ok(())).is_ok() {
                    runtime.block_on(run_proxy(websocket, incoming, writes));
                }
                Ok(())
            })();
            if let Err(error) = result {
                let _ = ready.send(Err(error));
            }
        })
        .map_err(OpenError::Spawn)?;
    wait_for_proxy(connected, deadline).map_err(OpenError::Proxy)?;
    Ok(Outgoing::Proxy(outgoing))
}

pub(super) async fn run_proxy(
    websocket: WebSocketStream<tokio::net::UnixStream>,
    incoming: mpsc::Sender<Result<Value, IncomingError>>,
    mut writes: async_mpsc::Receiver<ProxyWrite>,
) {
    let (mut sink, mut stream) = websocket.split();
    let read = async {
        while let Some(message) = stream.next().await {
            let result = match message {
                Ok(Message::Text(text)) => serde_json::from_str(&text)
                    .map_err(|error| IncomingError::Malformed(error.to_string())),
                Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                Ok(Message::Close(_)) => break,
                Ok(_) => Err(IncomingError::Malformed("expected WebSocket text".into())),
                Err(error) => Err(IncomingError::Read(io::Error::other(error))),
            };
            let changed=result.as_ref().is_ok_and(super::user_input::may_change_questions);
            let invalid = result.is_err();
            if incoming.send(result).is_err() || invalid {
                break;
            }
            if changed {crate::mcp::catalog_watch::question_changed();}
        }
    };
    let write = async {
        while let Some(ProxyWrite {
            text,
            deadline,
            done,
        }) = writes.recv().await
        {
            let result = if Instant::now() >= deadline {
                Err(proxy_timeout())
            } else {
                match tokio::time::timeout_at(
                    deadline.into(),
                    sink.send(Message::Text(text.into())),
                )
                .await
                {
                    Ok(result) => result.map_err(io::Error::other),
                    Err(_) => Err(proxy_timeout()),
                }
            };
            let failed = result.is_err();
            if done.send(result).is_err() || failed {
                break;
            }
        }
    };
    tokio::select! {
        () = read => (),
        () = write => (),
    }
    drop(incoming);
    crate::mcp::catalog_watch::question_changed();
}

pub(super) fn wait_for_proxy(receiver: Receiver<io::Result<()>>, deadline: Instant) -> io::Result<()> {
    receiver
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|error| match error {
            RecvTimeoutError::Timeout => proxy_timeout(),
            RecvTimeoutError::Disconnected => proxy_disconnected(),
        })?
}

pub(super) fn proxy_timeout() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "Codex proxy deadline elapsed")
}

pub(super) fn proxy_disconnected() -> io::Error {
    io::Error::new(io::ErrorKind::BrokenPipe, "Codex proxy disconnected")
}

#[cfg(unix)]
pub(super) fn write_before_deadline(
    stdin: &mut ChildStdin,
    bytes: &[u8],
    deadline: Instant,
) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let fd = stdin.as_raw_fd();
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let result = (|| {
        let mut remaining_bytes = bytes;
        while !remaining_bytes.is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "Codex pipe write deadline",
                ));
            }
            let millis = remaining
                .as_millis()
                .saturating_add(1)
                .min(i32::MAX as u128) as i32;
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&mut pfd, 1, millis) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if ready == 0 {
                continue;
            }
            match stdin.write(remaining_bytes) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "Codex pipe closed",
                    ));
                }
                Ok(written) => remaining_bytes = &remaining_bytes[written..],
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    })();
    let restored = unsafe { libc::fcntl(fd, libc::F_SETFL, flags) };
    if restored < 0 && result.is_ok() {
        return Err(io::Error::last_os_error());
    }
    result
}

impl Drop for CodexConnection {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        self.outgoing.take();
    }
}
