use super::adapter;
use serde::Deserialize;
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetPeerProfile {
    pub host: String,
    pub instance: String,
    pub harness: String,
    pub endpoint: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub relay_target: Option<String>,
    /// Roster key (or roster name) of the peer's meshd. When set, calls go over
    /// meshd first; `endpoint` stays only as the explicit fallback, and may be
    /// empty for a meshd-only peer.
    #[serde(default)]
    pub mesh_peer: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerProfile {
    pub adapter_backend: Option<herder::adapters::external_registry::Backend>,
    #[serde(default)]
    pub native_exec: Option<herder::workflows::native_policy::NativeExecConfig>,
    #[serde(default = "default_owner_request_limit", deserialize_with = "owner_request_limit")]
    pub request_limit: usize,
    #[serde(default)]
    pub session_list_node_slots: Option<serde_json::Value>,
    #[serde(default)]
    pub fleet_peers: Vec<FleetPeerProfile>,
    /// Explicitly allow metadata inventory of this profile by its owning principal.
    #[serde(default)]
    pub codex_metadata_inventory: bool,
    #[serde(default)]
    pub fresh_remote_codex_authority: bool,
    #[serde(default)]
    pub restrict_cwd: bool,
    /// Trusted parent/caller session supplied by the protected launcher.
    /// This is attribution evidence only and never an authorization grant.
    #[serde(default)]
    pub caller_session: Option<herder::mcp::catalog::DeliveryPeer>,
    /// Text the owner wants in front of every parent notification; a stand
    /// marks its test callbacks with it. Empty in production.
    #[serde(default)]
    pub callback_message_prefix: Option<String>,
    pub principal: String,
    pub node: String,
    pub instance: String,
    pub executable: PathBuf,
    pub code_home: PathBuf,
    pub cwd: PathBuf,
    pub kind: String,
    #[serde(default)]
    pub ahap_script: Option<PathBuf>,
    /// Literal argv for a protected, direct AHAP executable (even `[]` opts in).
    pub ahap_args: Option<Vec<String>>,
    #[serde(default)]
    pub ahap_base_url: Option<String>,
    #[serde(default)]
    pub ahap_env: BTreeMap<String, String>,
    #[serde(default)]
    pub existing_sessions: Vec<herder::application::scoped_stop::enroll::ExistingSessionApproval>,
    #[serde(default)]
    pub codex_recovery: Option<herder::application::scoped_stop::session_recovery::RecoveryProfile>,
    #[serde(default)]
    pub codex_autopilot:
        Option<herder::application::scoped_stop::session_autopilot::AutopilotProfile>,
    #[serde(default)]
    pub opencode_recovery:
        Option<herder::application::scoped_stop::session_recovery::RecoveryProfile>,
    #[serde(default)]
    pub browser_recovery:
        Option<herder::application::scoped_stop::session_recovery::RecoveryProfile>,
}
pub(super) fn default_owner_request_limit() -> usize {
    herder::mcp::transport::DEFAULT_OWNER_REQUEST_LIMIT
}
pub(super) fn owner_request_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<usize, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(herder::mcp::limits::resolve_limit(Some(&value.to_string()), default_owner_request_limit(), 1, herder::mcp::transport::MAX_OWNER_REQUEST_LIMIT))
}
impl OwnerProfile {
    /// The writer lease this adapter's runner declares; `None` when it writes without one.
    pub fn lease_writer(&self) -> Option<super::super::owner_enroll::profiles::LeaseWriter> {
        adapter(&self.kind).lease_writer
    }

    /// The protected profile has already selected and validated the child.
    pub fn has_ahap_runner(&self) -> bool {
        self.ahap_script.is_some()
            || self.ahap_args.is_some()
            || adapter(&self.kind).browser
            || adapter(&self.kind).native_runner
            || adapter(&self.kind).lease_writer.is_some()
    }

    pub fn has_native_codex_binding(&self) -> bool {
        adapter(&self.kind).thread_binding
            && ["AHAP_CODEX_BIN", "CODEX_HOME", "AHAP_CODEX_CWD"]
                .iter()
                .all(|name| self.ahap_env.contains_key(*name))
    }
}

#[test]
fn owner_profile_does_not_infer_a_harness() {
    use serde_json::{from_value, json};
    let mut profile = json!({"principal":"fixture","node":"node","instance":"owner",
        "executable":"/runner","code_home":"/home","cwd":"/work"});
    assert!(from_value::<OwnerProfile>(profile.clone()).is_err());
    profile["kind"] = json!("fixture-adapter");
    assert_eq!(from_value::<OwnerProfile>(profile).unwrap().kind, "fixture-adapter");
}
