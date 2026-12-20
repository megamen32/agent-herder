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

pub fn loopback_address(listener: &TcpListener) -> SocketAddr {
    listener.local_addr().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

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
