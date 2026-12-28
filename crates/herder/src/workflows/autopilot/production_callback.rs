//! Edge for `Edges::callback` of both transports: a Claude session is woken through the callback sender,
//! a herder session through a deliver call, with the same catalog request and `callback:<sha256>` key that
//! `McpTaskServer::callback_deliver` builds. The key is the pause episode key, so a retry of
//! the same episode is the same delivery.
use super::{effect_receipt::NOT_SENT, session_edge::refusal, session_source::native_callback};
use crate::mcp::{catalog, transport::ApplicationPort};
use crate::workflows::remote_poll::delivery_may_have_landed;
use rmcp::model::CallToolResult;
use sha2::{Digest, Sha256};

pub const UNREACHABLE: &str = "callback unavailable: the workflow host has no deliver port";
pub const UNKNOWN: &str = "callback outcome unknown: reconcile by callback key, do not resend";
pub const REFUSED: &str = "callback refused by the parent thread; nothing was delivered";

/// Pure: the stable request key, identical to `McpTaskServer::callback_deliver`.
pub fn callback_request_key(key: &str) -> String {
    let digest: String = Sha256::digest(key.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("callback:{digest}")
}

/// Pure: the deliver request that wakes `thread`. A callback starts a new turn in the parent.
pub fn callback_request(thread: &str, key: &str, message: &str) -> catalog::Request {
    catalog::Request::Deliver(catalog::Deliver::Session {
        settings: None,
        session_ref: thread.to_owned(),
        message: message.to_owned(),
        attachments: None,
        mode: catalog::DeliveryMode::Start,
        request_key: callback_request_key(key),
        sender: None,
        expected_turn: None,
    })
}

/// Pure: the outcome of one deliver call. A reply that may have landed is never reported as sent. A refusal of
/// this delivery (`NOT_SENT`) spends its key: the report goes again under the next one.
pub fn outcome(received: Option<&CallToolResult>) -> Result<(), String> {
    match received {
        None => Err(UNREACHABLE.to_owned()),
        Some(result) if result.is_error != Some(true) => Ok(()),
        Some(result) if delivery_may_have_landed(result) => Err(UNKNOWN.to_owned()),
        Some(result) => Err(result.structured_content.as_ref().and_then(refusal).map_or_else(
            || REFUSED.to_owned(),
            |refusal| format!("{NOT_SENT}callback refused by the parent thread ({refusal}); sent again on the next minute"),
        )),
    }
}

/// Effect: the report of a run to its thread. A Claude session (`session_…`) is woken through the callback
/// sender; any other thread is a herder session, reached through `port`, which knows every owner instance.
pub async fn deliver(
    app: &crate::workflows::WorkflowApplication, port: &dyn ApplicationPort, key: &str, thread: &str, text: &str,
) -> Result<(), String> {
    let host = app.host.as_ref().ok_or(UNREACHABLE)?;
    if native_callback(thread) {
        let sender = host.callback.as_ref().ok_or(UNREACHABLE)?;
        // The input id is the intent key: a repeated send of the same callback is the same input.
        return sender.send(thread, text, key).map(|_| ()).map_err(|error| format!("callback not confirmed: {error}"));
    }
    let received = port.call(&host.identity, callback_request(thread, key, text)).await;
    outcome(received.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn autopilot_callback_key_matches_sha256_of_key() {
        // sha256("abc") and sha256("") are the standard test vectors.
        assert_eq!(
            callback_request_key("abc"),
            "callback:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad",
        );
        assert_eq!(
            callback_request_key(""),
            "callback:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
        );
    }

    #[test]
    fn autopilot_callback_request_table() {
        let cases = [("thread-1", "pause:a", "text"), ("", "", "")];
        for (thread, key, message) in cases {
            match callback_request(thread, key, message) {
                catalog::Request::Deliver(catalog::Deliver::Session {
                    session_ref,
                    message: got,
                    mode,
                    request_key,
                    expected_turn,
                    ..
                }) => {
                    assert_eq!(session_ref, thread);
                    assert_eq!(got, message);
                    assert!(matches!(mode, catalog::DeliveryMode::Start));
                    assert_eq!(request_key, callback_request_key(key));
                    assert!(expected_turn.is_none());
                }
                _ => panic!("request is not a session deliver"),
            }
        }
    }

    #[test]
    fn autopilot_callback_outcome_table() {
        let plain = || CallToolResult::structured(json!({"ok": true}));
        let refused = || {
            let mut result = CallToolResult::structured(json!({"code": "refused"}));
            result.is_error = Some(true);
            result
        };
        let unknown = || {
            let mut result = CallToolResult::structured(json!({"effect": "unknown"}));
            result.is_error = Some(true);
            result
        };
        let ok = plain();
        let no = refused();
        let maybe = unknown();
        let cases: [(&str, Option<&CallToolResult>, Result<(), &str>); 4] = [
            ("no port", None, Err(UNREACHABLE)),
            ("accepted", Some(&ok), Ok(())),
            ("refused", Some(&no), Err(REFUSED)),
            ("may have landed", Some(&maybe), Err(UNKNOWN)),
        ];
        for (name, received, expected) in cases {
            assert_eq!(outcome(received), expected.map_err(str::to_owned), "{name}");
        }
        let full = CallToolResult::structured_error(json!({"code": "adapter_refused", "effect": "none", "reason": "browser_tab_capacity"}));
        let error = outcome(Some(&full)).unwrap_err();
        assert!(error.starts_with(NOT_SENT) && error.contains("adapter_refused: browser_tab_capacity"), "{error}");
    }
}
