//! Read-only process identity shared by native platforms. No authority,
//! process-tree ownership, execution or termination is exposed here.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProcessIdentity {
    pub node_ref: String,
    pub boot_id: String,
    pub pid: u32,
    /// Kernel birth cookie, scoped to node and boot. Linux uses /proc starttime;
    /// Darwin uses proc_uniqidentifierinfo.p_uniqueid, which survives exec.
    pub start_ticks: u64,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcessObservation {
    Alive,
    Gone,
    Unknown,
}

#[cfg(windows)]
#[path = "process/windows/identity.rs"]
mod win32;

#[cfg(windows)]
fn from_windows(fields: win32::telemetry_identity::IdentityFields) -> ProcessIdentity {
    ProcessIdentity {
        node_ref: fields.node_ref,
        boot_id: fields.boot_id,
        pid: fields.pid,
        start_ticks: fields.start_ticks,
    }
}

#[cfg(windows)]
fn to_windows(identity: &ProcessIdentity) -> win32::telemetry_identity::IdentityFields {
    win32::telemetry_identity::IdentityFields {
        node_ref: identity.node_ref.clone(),
        boot_id: identity.boot_id.clone(),
        pid: identity.pid,
        start_ticks: identity.start_ticks,
    }
}

/// Capture the native read-only identity for an explicitly local node.
#[cfg(windows)]
pub fn capture_process(pid: u32, local_node: &str) -> std::io::Result<ProcessIdentity> {
    win32::telemetry_identity::capture_process(pid, local_node).map(from_windows)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn capture_process(pid: u32, local_node: &str) -> std::io::Result<ProcessIdentity> {
    // Existing native implementation, with its exact historical semantics.
    crate::process::capture_process(pid, local_node)
}

/// Read-only observation. The caller must supply the independently trusted
/// local node, not copy the node from an incoming identity. A foreign node
/// must not trigger native inspection or match a local PID.
#[cfg(windows)]
pub fn observe_process(expected: &ProcessIdentity, local_node: &str) -> ProcessObservation {
    use win32::telemetry_identity::IdentityObservation as Native;
    match win32::telemetry_identity::observe_process(&to_windows(expected), local_node) {
        Native::Alive => ProcessObservation::Alive,
        Native::Gone => ProcessObservation::Gone,
        Native::Unknown => ProcessObservation::Unknown,
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn observe_process(expected: &ProcessIdentity, local_node: &str) -> ProcessObservation {
    if local_node.trim().is_empty() || expected.node_ref != local_node {
        return ProcessObservation::Unknown;
    }
    crate::process::observe_process(expected)
}

/// Native read-only cumulative CPU counters and instantaneous memory
/// counters for an already-known, exact local process. Windows-only seam;
/// no process listing or execution authority is implied.
#[cfg(windows)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessResourceSample {
    pub identity: ProcessIdentity,
    pub working_set_bytes: u64,
    pub private_commit_bytes: u64,
    pub user_cpu_100ns: u64,
    pub kernel_cpu_100ns: u64,
}

#[cfg(windows)]
pub fn read_process_resources(expected: &ProcessIdentity, local_node: &str)
    -> std::io::Result<ProcessResourceSample>
{
    let counters = win32::telemetry_identity::read_resources(&to_windows(expected), local_node)?;
    Ok(ProcessResourceSample { identity: expected.clone(),
        working_set_bytes: counters.working_set_bytes,
        private_commit_bytes: counters.private_commit_bytes,
        user_cpu_100ns: counters.user_cpu_100ns,
        kernel_cpu_100ns: counters.kernel_cpu_100ns })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn original_receipt_and_observation_serialization_is_unchanged() {
        let legacy = r#"{"node_ref":"old-node","boot_id":"old-linux-boot","pid":42,"start_ticks":12345}"#;
        let parsed: ProcessIdentity = serde_json::from_str(legacy).unwrap();
        assert_eq!(parsed.pid, 42);
        assert_eq!(serde_json::to_string(&parsed).unwrap(), legacy);
        let wrong = r#"{"node_ref":"old-node","boot_id":"boot","pid":42,"start_ticks":1,"extra":true}"#;
        assert!(serde_json::from_str::<ProcessIdentity>(wrong).is_err());
        assert_eq!(serde_json::to_string(&ProcessObservation::Alive).unwrap(), r#""alive""#);
        assert_eq!(serde_json::to_string(&ProcessObservation::Gone).unwrap(), r#""gone""#);
        assert_eq!(serde_json::to_string(&ProcessObservation::Unknown).unwrap(), r#""unknown""#);
    }

    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    #[test]
    fn foreign_node_always_unknown_before_native_inspection() {
        let expected = ProcessIdentity {
            node_ref: "foreign-node".into(), boot_id: "untrusted".into(),
            pid: std::process::id(), start_ticks: 1,
        };
        assert_eq!(observe_process(&expected, "local-node"), ProcessObservation::Unknown);
    }

    #[cfg(windows)]
    #[test]
    fn windows_native_wrapper_uses_real_serialized_identity() {
        let expected = capture_process(std::process::id(), "local-node")
            .expect("native Windows kernel identity capability");
        assert!(expected.boot_id.starts_with("windows-telemetry-v1:"));
        assert_ne!(expected.start_ticks, 0);
        let roundtrip: ProcessIdentity = serde_json::from_str(&serde_json::to_string(&expected).unwrap()).unwrap();
        assert_eq!(roundtrip, expected);
        assert_eq!(observe_process(&roundtrip, "local-node"), ProcessObservation::Alive);
        assert_eq!(observe_process(&roundtrip, "foreign-node"), ProcessObservation::Unknown);
        let sample = read_process_resources(&roundtrip, "local-node").unwrap();
        assert_eq!(sample.identity, roundtrip);
        assert!(sample.working_set_bytes > 0);
        assert!(read_process_resources(&roundtrip, "foreign-node").is_err());
        let mut wrong = expected;
        wrong.start_ticks ^= 1;
        if wrong.start_ticks == 0 { wrong.start_ticks = 2; }
        assert_eq!(observe_process(&wrong, "local-node"), ProcessObservation::Gone);
    }
}
