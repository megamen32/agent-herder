use std::path::PathBuf;
use std::{env, os::unix::net::UnixStream};

#[derive(Debug, PartialEq, Eq)]
pub enum Transport {
    Shared(PathBuf),
    PrivateStdio,
}

pub fn select(
    configured: Option<PathBuf>,
    discovered: Option<PathBuf>,
    available: bool,
) -> Transport {
    match (configured.or(discovered), available) {
        (Some(path), true) => Transport::Shared(path),
        _ => Transport::PrivateStdio,
    }
}

pub fn socket_path(configured: Option<PathBuf>, code_home: &std::path::Path) -> Option<PathBuf> {
    let default_home = env::var_os("HOME").map(|home| PathBuf::from(home).join(".codex"));
    let same_home = default_home
        .as_ref()
        .and_then(|home| home.canonicalize().ok())
        .zip(code_home.canonicalize().ok())
        .is_some_and(|(a, b)| a == b);
    let configured = configured.or_else(|| {
        same_home
            .then(|| env::var_os("CODEX_APP_SERVER_SOCKET").map(PathBuf::from))
            .flatten()
    });
    let discovered = default_home
        .filter(|_| same_home)
        .map(|home| home.join("app-server-control/app-server-control.sock"));
    let candidate = configured.as_ref().or(discovered.as_ref());
    let available = candidate
        .and_then(|path| super::connection::resolve_socket(path, unsafe { libc::geteuid() }).ok())
        .is_some_and(|path| UnixStream::connect(path).is_ok());
    match select(configured, discovered, available) {
        Transport::Shared(path) => Some(path),
        Transport::PrivateStdio => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_selection_prefers_configured_and_requires_connection() {
        let configured = Some(PathBuf::from("/configured"));
        let discovered = Some(PathBuf::from("/discovered"));
        assert_eq!(
            select(configured.clone(), discovered.clone(), true),
            Transport::Shared(configured.clone().unwrap())
        );
        assert_eq!(
            select(None, discovered.clone(), true),
            Transport::Shared(discovered.clone().unwrap())
        );
        assert_eq!(
            select(configured, discovered, false),
            Transport::PrivateStdio
        );
        assert_eq!(select(None, None, true), Transport::PrivateStdio);
    }

    #[test]
    fn socket_probe_uses_listener_and_falls_back_when_closed() {
        let directory = tempfile::tempdir().unwrap();
        let socket = directory.path().join("codex.sock");
        let listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert_eq!(
            socket_path(Some(socket.clone()), directory.path()),
            Some(socket.clone())
        );
        drop(listener);
        assert_eq!(socket_path(Some(socket), directory.path()), None);
    }
}
