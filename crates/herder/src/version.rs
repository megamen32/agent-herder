//! Versions shared by the Herder binary and external adapter protocol.
//!
//! Keep protocol compatibility decisions here: a minor version adds optional
//! fields and a major version may change the contract.

/// The AHAP adapter protocol version emitted to an external runner.
pub const AHAP_PROTOCOL_VERSION: &str = "0.1";
/// Major AHAP contract version. A different major is incompatible.
pub const AHAP_PROTOCOL_MAJOR: u16 = 0;
/// Minor AHAP contract version. A newer minor remains compatible.
pub const AHAP_PROTOCOL_MINOR: u16 = 1;

/// Whether a peer's AHAP version can be used by this Herder.
///
/// The protocol is `major.minor`; malformed or missing versions are not
/// compatible. Minor additions are compatible, while a major change is not.
pub fn ahap_protocol_compatible(peer: &str) -> bool {
    peer.split_once('.')
        .and_then(|(major, _minor)| major.parse::<u16>().ok())
        == Some(AHAP_PROTOCOL_MAJOR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_protocol_is_self_compatible() {
        assert!(ahap_protocol_compatible(AHAP_PROTOCOL_VERSION));
        assert_eq!(AHAP_PROTOCOL_VERSION, format!("{AHAP_PROTOCOL_MAJOR}.{AHAP_PROTOCOL_MINOR}"));
    }

    #[test]
    fn minor_additions_are_compatible_but_major_changes_are_not() {
        assert!(ahap_protocol_compatible("0.2"));
        assert!(!ahap_protocol_compatible("1.0"));
        assert!(!ahap_protocol_compatible("not-a-version"));
    }
}
