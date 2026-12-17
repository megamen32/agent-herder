//! Who is behind a lease, and the pure decision whether that holder is dead.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Free-text goal plus where the process lives. All fields are advisory; a
/// holder that supplies none is still a valid holder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct HolderInfo {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purpose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}
impl HolderInfo {
    pub fn is_empty(&self) -> bool {
        self.purpose.is_none() && self.harness.is_none() && self.host.is_none() && self.pid.is_none()
    }
}
/// A holder is dead only when its pid lives on this host and no such process
/// exists. Anything unknown counts as alive (the TTL decides): fail open.
pub fn is_orphan(info: Option<&HolderInfo>, local_host: &str, pid_alive: bool) -> bool {
    match info {
        Some(HolderInfo { host: Some(host), pid: Some(_), .. }) => host == local_host && !pid_alive,
        _ => false,
    }
}
