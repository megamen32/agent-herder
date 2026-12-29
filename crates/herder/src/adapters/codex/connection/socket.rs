use super::*;

pub(super) fn read_responses(stdout: impl io::Read, sender: mpsc::Sender<Result<Value, IncomingError>>) {
    let mut reader = BufReader::new(stdout);
    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => {
                let _ = sender.send(Err(IncomingError::Disconnected));
                crate::mcp::catalog_watch::question_changed();
                return;
            }
            Ok(_) => match serde_json::from_str(&line) {
                Ok(response) => {
                    let changed=super::user_input::may_change_questions(&response);
                    if sender.send(Ok(response)).is_err() {
                        return;
                    }
                    if changed {crate::mcp::catalog_watch::question_changed();}
                }
                Err(error) => {
                    let _ = sender.send(Err(IncomingError::Malformed(error.to_string())));
                crate::mcp::catalog_watch::question_changed();
                    return;
                }
            },
            Err(error) => {
                let _ = sender.send(Err(IncomingError::Read(error)));
                crate::mcp::catalog_watch::question_changed();
                return;
            }
        }
    }
}

#[cfg(unix)]
pub(super) fn resolve_socket(path: &Path, uid: u32) -> io::Result<PathBuf> {
    validate_socket_path(path)?;
    let configured = fs::symlink_metadata(path)?;
    if !configured.is_symlink() && !configured.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a Unix socket or its alias",
        ));
    }
    if configured.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "socket path has a different owner",
        ));
    }

    verify_socket_directories(path, uid)?;
    let resolved = path.canonicalize()?;
    if resolved != path {
        validate_socket_path(&resolved)?;
        verify_socket_directories(&resolved, uid)?;
    }
    SocketAddr::from_pathname(&resolved)?;
    let endpoint = fs::symlink_metadata(&resolved)?;
    if !endpoint.file_type().is_socket() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a Unix socket at the resolved path",
        ));
    }
    if endpoint.uid() != uid {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "resolved socket has a different owner",
        ));
    }
    Ok(resolved)
}

#[cfg(unix)]
pub(super) fn validate_socket_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || path.components().any(|part| part == Component::ParentDir)
        || path
            .as_os_str()
            .as_encoded_bytes()
            .iter()
            .any(u8::is_ascii_control)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected an absolute socket path",
        ));
    }
    Ok(())
}

#[cfg(unix)]
pub(super) fn verify_socket_directories(path: &Path, uid: u32) -> io::Result<()> {
    // The CLI connects by pathname. A sticky parent such as /tmp is safe
    // for entries owned by the runtime user or root.
    let trusted_owner = |info: &fs::Metadata| info.uid() == uid || info.uid() == 0;
    for directory in path.ancestors().skip(1) {
        let entry = fs::symlink_metadata(directory)?;
        let owned = trusted_owner(&entry);
        let info = if entry.is_symlink() {
            fs::metadata(directory)?
        } else {
            entry
        };
        if !info.is_dir()
            || !owned
            || !trusted_owner(&info)
            || (info.mode() & 0o022 != 0 && info.mode() & 0o1000 == 0)
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "untrusted directory in app-server socket path",
            ));
        }
    }
    Ok(())
}

pub(super) fn require_directory(name: &'static str, path: &Path) -> Result<(), OpenError> {
    if !path.is_absolute() {
        return Err(OpenError::DirectoryNotAbsolute {
            name,
            path: path.to_path_buf(),
        });
    }
    if !fs::metadata(path).is_ok_and(|metadata| metadata.is_dir()) {
        return Err(OpenError::DirectoryUnavailable {
            name,
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

#[cfg(test)]
mod portable_read_tests {
    use super::*;
    #[test]
    fn response_decoder_is_transport_independent_and_stops_on_malformed_frame() {
        let (tx, rx) = mpsc::channel();
        let data = b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}\n\
{\"jsonrpc\":\"2.0\",\"method\":\"notification\"}\n\
not-json\n\
{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{}}\n";
        read_responses(io::Cursor::new(data), tx);
        assert!(matches!(rx.recv().unwrap(), Ok(v) if v["id"] == 1));
        assert!(matches!(rx.recv().unwrap(), Ok(v) if v["method"] == "notification"));
        assert!(matches!(rx.recv().unwrap(), Err(IncomingError::Malformed(_))));
        assert!(rx.try_recv().is_err());
    }
}
