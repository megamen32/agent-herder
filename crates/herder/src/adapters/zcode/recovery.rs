//! Exact admission evidence from the configured AHAP runner.
use super::{AhapOpenCode, ReadError, RequestKey, SessionAddress};
use serde_json::{Value, json};

pub(super) fn read_messages(
    port: &AhapOpenCode,
    target: &SessionAddress,
    key: &RequestKey,
) -> Result<Value, ReadError> {
    let verify_session = || {
        let session = port.raw_call("getSession", json!({"id":target.native_session_id}))?;
        if session["id"].as_str() != Some(target.native_session_id.as_str())
            || session["harness"].as_str() != Some(port.policy.harness.as_str())
        {
            return Err(ReadError("AHAP session identity mismatch".into()));
        }
        Ok(())
    };
    if port.policy.harness == "zcode" {
        // After a lost send ACK and runner EOF only getSessionMessages may
        // reopen the read transport. Verify identity before using its rows.
        let messages = port.messages(target, 200)?;
        verify_session()?;
        return Ok(messages);
    }
    verify_session()?;
    if port.policy.harness == "claude"
        || (port.native_browser()
            && (port.policy.harness == "zai"
                || port.capabilities()["nativeProtocol"] == "herder-extension"))
    {
        port.raw_call(
            "getSessionMessages",
            json!({"id":target.native_session_id, "limit":200, "recoverInputId":key.0}),
        )
    } else {
        port.messages(target, 200)
    }
}
