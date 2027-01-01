//! Keep the 0.1 envelope, which shipped adapters check literally. New peers
//! compare protocolVersion and consult the advertised methods instead.
use crate::compatibility::{Compatibility, compare};
use serde_json::{Value, json};

pub const VERSION: &str = "0.2";
pub const LEGACY_VERSION: &str = "0.1";
pub const MCP_KEY: &str = "agent-herder/ahap";
pub const UPDATE_CLIENT: i32 = -32002;
pub const UPDATE_ADAPTER: i32 = -32003;
const CLIENT_MESSAGE: &str = "Incompatible AHAP major: update the Herder connecting to this adapter.";
const ADAPTER_MESSAGE: &str = "Incompatible AHAP major: update the adapter.";

pub fn compatible(offered: Option<&str>) -> Compatibility {
    compare(VERSION, offered, LEGACY_VERSION)
}

pub fn initialize(harness: &str, build: &str) -> Value {
    json!({"harness":harness,"ahapVersion":LEGACY_VERSION,"protocolVersion":VERSION,
        "buildVersion":build,"capabilities":{"events":true}})
}

pub fn refusal(code: i32) -> Option<&'static str> {
    match code {
        UPDATE_CLIENT => Some(CLIENT_MESSAGE),
        UPDATE_ADAPTER => Some(ADAPTER_MESSAGE),
        _ => None,
    }
}

pub(crate) fn check_client(offered: Option<&str>) -> Result<(), (i32, &'static str)> {
    match compatible(offered) {
        Compatibility::UpdateRemote => Err((UPDATE_CLIENT, CLIENT_MESSAGE)),
        Compatibility::UpdateLocal => Err((UPDATE_ADAPTER, ADAPTER_MESSAGE)),
        _ => Ok(()),
    }
}

pub fn is_refusal_message(message: &str) -> bool {
    [UPDATE_CLIENT, UPDATE_ADAPTER].iter().any(|&code| refusal(code) == Some(message))
}

/// A remote error cannot inject instructions; only the two known codes are used.
pub fn verify_reply(result: &Value) -> Result<(), i32> {
    match compatible(result["protocolVersion"].as_str().or(result["ahapVersion"].as_str())) {
        Compatibility::UpdateRemote => Err(UPDATE_ADAPTER),
        Compatibility::UpdateLocal => Err(UPDATE_CLIENT),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_adapters_see_the_existing_envelope() {
        let request = initialize("zcode", "0.3.0-dev.42+g01234567");
        assert_eq!(request["ahapVersion"], "0.1");
        assert_eq!(request["protocolVersion"], VERSION);
        assert_eq!(request["buildVersion"], "0.3.0-dev.42+g01234567");
        assert_eq!(request["capabilities"]["events"], true);
    }

    #[test]
    fn a_missing_version_or_new_minor_does_not_disable_an_adapter() {
        assert_eq!(compatible(None), Compatibility::Legacy);
        assert_eq!(verify_reply(&json!({"harness":"zcode"})), Ok(()));
        assert_eq!(verify_reply(&json!({"protocolVersion":"0.38"})), Ok(()));
        assert_eq!(verify_reply(&json!({"protocolVersion":"1.0"})), Err(UPDATE_CLIENT));
        assert_eq!(check_client(Some("1.0")), Err((UPDATE_ADAPTER, ADAPTER_MESSAGE)));
        assert_eq!(check_client(Some("0.38")), Ok(()));
        assert!(refusal(UPDATE_ADAPTER).unwrap().ends_with("update the adapter."));
        assert!(refusal(UPDATE_CLIENT).unwrap().contains("update the Herder"));
        assert!(is_refusal_message(refusal(UPDATE_CLIENT).unwrap()));
        assert!(!is_refusal_message("private provider failure"));
        assert_eq!(refusal(-32602), None);
    }
}
