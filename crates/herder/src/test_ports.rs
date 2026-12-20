//! Loopback listeners for test fixtures. The host's ephemeral range (15000-65000) overlaps
//! the k3s NodePort range, where kube-proxy rejects connections to a port that no
//! service backs. A fixture bound there would be refused although it is listening.
use std::net::{SocketAddr, TcpListener};

pub fn is_reserved(port: u16) -> bool {
    (30000..=32767).contains(&port)
}

/// Bind 127.0.0.1 on a free port that no host firewall rule can claim.
pub fn loopback_listener() -> TcpListener {
    loop {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        if !is_reserved(loopback_address(&listener).port()) {
            return listener;
        }
    }
}

/// Same as `loopback_listener`, for tokio fixtures (call inside a runtime).
pub fn loopback_listener_async() -> tokio::net::TcpListener {
    let std = loopback_listener();
    std.set_nonblocking(true).unwrap();
    tokio::net::TcpListener::from_std(std).unwrap()
}

pub fn loopback_address(listener: &TcpListener) -> SocketAddr {
    listener.local_addr().unwrap()
}

/// Source files that may still bind `127.0.0.1:0` themselves: the ChatGPT adapter belongs to
/// another thread, and binaries are separate crates that cannot reach this helper.
const STILL_DIRECT: &[&str] = &[
    "src/adapters/chatgpt/mod.rs",
    "src/bin/herder/launcher_acceptance.rs",
    "src/bin/herder_native_stdio/outboxes/notices.rs",
    "src/test_ports.rs",
];

/// Pure: which of `(path, text)` bind an ephemeral loopback port outside the helper.
pub fn direct_binders<'a>(files: &'a [(String, String)]) -> Vec<&'a str> {
    files
        .iter()
        .filter(|(path, _)| !STILL_DIRECT.iter().any(|ok| path == ok))
        .filter(|(_, text)| text.contains("127.0.0.1:0"))
        .map(|(path, _)| path.as_str())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sources(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<(String, String)>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                sources(&path, root, out);
            } else if path.extension().is_some_and(|e| e == "rs") {
                let rel = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
                out.push((rel, std::fs::read_to_string(&path).unwrap()));
            }
        }
    }

    #[test]
    fn direct_binders_names_only_files_outside_the_allow_list() {
        let files = vec![
            ("src/a.rs".to_string(), "bind(\"127.0.0.1:0\")".to_string()),
            ("src/b.rs".to_string(), "nothing".to_string()),
            ("src/adapters/chatgpt/mod.rs".to_string(), "127.0.0.1:0".to_string()),
        ];
        assert_eq!(direct_binders(&files), vec!["src/a.rs"]);
    }

    #[test]
    fn no_test_in_the_crate_binds_an_ephemeral_loopback_port_directly() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut files = Vec::new();
        sources(&root.join("src"), root, &mut files);
        assert_eq!(direct_binders(&files), Vec::<&str>::new());
    }

    #[test]
    fn nodeport_range_is_reserved_and_the_rest_is_not() {
        for (port, reserved) in [
            (29999, false),
            (30000, true),
            (30481, true),
            (32767, true),
            (32768, false),
            (15000, false),
        ] {
            assert_eq!(is_reserved(port), reserved, "{port}");
        }
    }

    #[test]
    fn fixture_listeners_never_land_in_the_nodeport_range() {
        let held: Vec<_> = (0..400).map(|_| loopback_listener()).collect();
        for listener in &held {
            let port = loopback_address(listener).port();
            assert!(!is_reserved(port), "fixture bound reserved port {port}");
        }
    }
}
