//! Independent wire versions. Product versions identify builds, not compatibility.
use serde_json::{json, Value};

pub const AHAP: &str = "0.1";
pub const PEER: &str = "0.1";
pub const PEER_META: &str = "io.agent-herder/peer";
pub const LEGACY: &str = "0.1";

fn major(version: &str) -> Option<u32> {
    let (major, minor) = version.split_once('.')?;
    fn number(part: &str) -> Option<u32> {
        if part.is_empty()
            || (part.len() > 1 && part.starts_with('0'))
            || !part.bytes().all(|b| b.is_ascii_digit())
        {
            return None;
        }
        part.parse().ok()
    }
    number(minor)?;
    number(major)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Compatibility {
    Compatible,
    UpdateLocal,
    UpdateRemote,
    Unknown,
}

impl Compatibility {
    pub fn status(self) -> &'static str {
        match self {
            Self::Compatible => "compatible",
            Self::UpdateLocal => "update_local",
            Self::UpdateRemote => "update_remote",
            Self::Unknown => "unknown",
        }
    }

    pub fn error(
        self,
        update_local: &'static str,
        update_remote: &'static str,
    ) -> Option<&'static str> {
        match self {
            Self::UpdateLocal => Some(update_local),
            Self::UpdateRemote => Some(update_remote),
            _ => None,
        }
    }
}

pub fn compatibility(local: &str, remote: Option<&str>) -> Compatibility {
    use Compatibility::*;
    match (major(local), remote.and_then(major)) {
        (Some(a), Some(b)) if a == b => Compatible,
        (Some(a), Some(b)) if a < b => UpdateLocal,
        (Some(_), Some(_)) => UpdateRemote,
        _ => Unknown,
    }
}

/// Refuse only the peer request which explicitly names an incompatible major.
pub fn peer_refusal(tool: &str, hello: Option<&Value>) -> Option<(&'static str, &'static str)> {
    if tool == "discover_instances" {
        return None;
    }
    let version = hello?.get("protocolVersion")?.as_str();
    match compatibility(PEER, version) {
        Compatibility::UpdateRemote => Some((
            "fleet_update_caller",
            "Обновите Herder на машине, с которой пришёл запрос",
        )),
        Compatibility::UpdateLocal => Some((
            "fleet_update_peer",
            "Обновите Herder на машине, которая отвечает",
        )),
        _ => None,
    }
}

pub fn peer_hello() -> Value {
    json!({"protocolVersion":PEER,"version":crate::VERSION,"capabilities":["discover_instances"]})
}

pub fn ahap_client_hello(harness: &str) -> Value {
    let baseline = if compatibility(AHAP, Some(LEGACY)) == Compatibility::Compatible {
        LEGACY
    } else {
        AHAP
    };
    json!({"harness":harness,"ahapVersion":baseline,"supportedAhapVersion":AHAP,
        "herderVersion":crate::VERSION,"capabilities":{}})
}

/// An exact command-line flag, never a partial match or a flag in a worker invocation.
pub fn version_requested(mut args: impl Iterator<Item = std::ffi::OsString>) -> bool {
    args.next().is_some_and(|arg| arg == "--version") && args.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn majors_agree_independently_of_minor() {
        use Compatibility::*;
        for (remote, expected, status, repair) in [
            (Some("0.9"), Compatible, "compatible", None),
            (Some("1.0"), UpdateLocal, "update_local", Some("local")),
            (Some("00.1"), Unknown, "unknown", None),
            (Some("0.1.1"), Unknown, "unknown", None),
            (None, Unknown, "unknown", None),
        ] {
            let actual = compatibility("0.1", remote);
            assert_eq!(actual, expected);
            assert_eq!(actual.status(), status);
            assert_eq!(actual.error("local", "remote"), repair);
        }
        assert_eq!(
            compatibility("1.0", Some("0.9")).error("local", "remote"),
            Some("remote")
        );
    }

    #[test]
    fn discovery_works_across_major_changes() {
        let future = json!({"protocolVersion":"9.0"});
        assert_eq!(peer_refusal("discover_instances", Some(&future)), None);
        assert_eq!(peer_refusal("session_list", None), None);
        assert_eq!(
            peer_refusal("session_list", Some(&future)).unwrap().0,
            "fleet_update_peer"
        );
    }

    #[test]
    fn hellos_name_the_wire_and_build_separately() {
        let adapter = ahap_client_hello("zcode");
        assert_eq!(adapter["supportedAhapVersion"], AHAP);
        assert_eq!(adapter["herderVersion"], crate::VERSION);
        assert!(adapter["capabilities"].is_object());
        let peer = peer_hello();
        assert_eq!(peer["protocolVersion"], PEER);
        assert_eq!(peer["version"], crate::VERSION);
        assert_eq!(peer["capabilities"], json!(["discover_instances"]));
    }

    #[test]
    fn only_a_lone_version_flag_is_handled() {
        let check = |args: &[&str]| version_requested(args.iter().map(|arg| (*arg).into()));
        assert!(check(&["--version"]));
        assert!(!check(&["--version", "extra"]));
        assert!(!check(&["worker", "--version"]));
        assert!(!check(&[]));
    }
}
