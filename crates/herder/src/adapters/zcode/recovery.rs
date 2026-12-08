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
    if uses_receipt_recovery(
        &port.policy.harness,
        &port.capabilities()["nativeProtocol"],
        port.native_browser(),
    ) {
        port.raw_call(
            "getSessionMessages",
            json!({"id":target.native_session_id, "limit":200, "recoverInputId":key.0}),
        )
    } else {
        port.messages(target, 200)
    }
}

fn uses_receipt_recovery(harness: &str, native_protocol: &Value, native_browser: bool) -> bool {
    harness == "claude"
        || (native_browser && (harness == "zai" || native_protocol == "herder-extension"))
        || (harness == "chatgpt" && native_protocol == "bezbrowser")
}

#[cfg(test)]
mod tests {
    use super::uses_receipt_recovery;
    use serde_json::json;

    #[test]
    fn chatgpt_bezbrowser_uses_the_exact_receipt_read() {
        assert!(uses_receipt_recovery(
            "chatgpt",
            &json!("bezbrowser"),
            false
        ));
        assert!(!uses_receipt_recovery(
            "chatgpt",
            &json!("direct-cdp"),
            true
        ));
    }

    #[test]
    fn ordinary_codex_and_opencode_recovery_stays_on_the_existing_read_path() {
        assert!(!uses_receipt_recovery("codex", &json!("direct"), false));
        assert!(!uses_receipt_recovery("opencode", &json!("direct"), false));
    }
}
