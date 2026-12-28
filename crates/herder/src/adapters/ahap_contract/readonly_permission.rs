//! Read-only projection of an exact native session permission snapshot.
//! Never publish pending request identifiers, contents or mutation capability.
use super::{HarnessPermissionState, Scope, Target};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ReadonlyPermissionState {
    pub target: Target,
    pub scope: Scope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_mode: Option<String>,
    pub can_set_mode: bool,
    pub pending_count: u32,
    pub observed_at: String,
}

fn valid(state: &ReadonlyPermissionState, target: &Target) -> bool {
    &state.target == target && state.scope == Scope::Session && !state.can_set_mode
        && state.current_mode.as_ref().is_none_or(|mode| !mode.is_empty() && mode.len() <= 64
            && mode.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
        && chrono::DateTime::parse_from_rfc3339(&state.observed_at).is_ok()
}

pub fn project_native(raw: Value, target: &Target) -> Option<ReadonlyPermissionState> {
    let native: HarnessPermissionState = serde_json::from_value(raw).ok()?;
    let summary = ReadonlyPermissionState {
        target: native.target,
        scope: native.scope,
        current_mode: native.current_mode,
        can_set_mode: false,
        pending_count: u32::try_from(native.pending_requests.len()).ok()?,
        observed_at: native.observed_at,
    };
    valid(&summary, target).then_some(summary)
}

pub fn verify_summary(raw: Value, target: &Target) -> Option<ReadonlyPermissionState> {
    let summary = serde_json::from_value(raw).ok()?;
    valid(&summary, target).then_some(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn exact_native_snapshot_is_read_only_and_discloses_count_only() {
        let target = Target { host_id:"host".into(), harness:"zcode".into(), session_id:"session".into() };
        let raw = json!({"target":target,"scope":"session","currentMode":"yolo","canSetMode":true,
            "supportedModes":["yolo"],"observedAt":"2026-12-25T00:00:00Z",
            "pendingRequests":[{"id":"secret-id","command":"secret-command","reason":"secret-reason","canRespond":true}]});
        let summary = project_native(raw.clone(), &target).unwrap();
        assert_eq!(summary.pending_count, 1);
        assert!(!summary.can_set_mode);
        let serialized = serde_json::to_value(summary).unwrap();
        assert!(!serialized.to_string().contains("secret-"));
        assert!(serialized.get("pendingRequests").is_none());
        assert!(verify_summary(serialized.clone(), &target).is_some());
        let mut mutated=serialized.clone();mutated["canSetMode"]=json!(true);
        assert!(verify_summary(mutated,&target).is_none());
        let mut mutated=serialized;mutated["pendingRequests"]=json!([]);
        assert!(verify_summary(mutated,&target).is_none());
        for (field,value) in [("scope",json!("workspace")),("observedAt",json!("invalid")),("pendingRequests",json!("malformed")),("currentMode",json!("unsafe content"))] {
            let mut bad=raw.clone(); bad[field]=value;
            assert!(project_native(bad,&target).is_none());
        }
        let mut wrong=raw;wrong["target"]["sessionId"]=json!("foreign");
        assert!(project_native(wrong,&target).is_none());
        assert!(project_native(Value::Null,&target).is_none());
    }
}
