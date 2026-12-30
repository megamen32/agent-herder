use super::*;
use crate::adapters::ahap_contract::{EventKind, Params};

fn unknown() -> Fault {
    Fault {
        code: -32000,
        message: "MiniMax abort outcome unknown; check the session before trying again",
        data: Some(json!({"outcome":"unknown","retryable":false})),
    }
}

pub(super) fn transcript(views: &Value) -> Read {
    let rows = views.as_array().ok_or(FAILED)?;
    let value = json!(rows.iter().map(|m| format!(
        "{}: {}", m["role"].as_str().unwrap_or_default(), m["text"].as_str().unwrap_or_default()
    )).collect::<Vec<_>>().join("\n"));
    // Leave room for the AHAP envelope; don't emit a partial or oversized result.
    (serde_json::to_vec(&value).map_err(|_| FAILED)?.len() < stdio::MAX as usize - 8192)
        .then_some(value).ok_or(FAILED)
}

fn abort_result(id: &str, body: &Value, at: &str) -> (Read, Option<HarnessEvent>) {
    if body.get("session_id").is_some_and(|native| native != id) {
        return (Err(unknown()), None);
    }
    match body["success"].as_bool() {
        Some(true) => (Ok(json!({"ok":true,"sessionId":id})), Some(HarnessEvent {
            kind: EventKind::SessionUpdated,
            harness: "minimax-code".into(),
            session_id: Some(id.into()),
            at: Some(at.into()),
            native_type: Some("desktop-abort-accepted".into()),
            status: None,
            message_id: None,
            permission_id: None,
            completion_state: None,
            data: None,
        })),
        Some(false) => (Ok(json!({"ok":false,"error":"MiniMax refused to abort this session"})), None),
        None => (Err(unknown()), None),
    }
}

impl Port {
    /// Desktop abort acts on the session's current turn, not an input ID.
    pub(super) fn stop(&self, params: &Params) -> (Read, Option<HarnessEvent>) {
        if params.input_id.is_some() {
            return (Ok(json!({"ok":false,"error":"MiniMax Desktop cannot abort by input ID"})), None);
        }
        let id = params.id.as_deref().unwrap_or_default();
        let reply = (|| {
            let port = self.controller().ok_or(FAILED)?;
            let session = self.get(port, id, "", None)?;
            identity(id, &session["session"])?;
            let url = endpoint(port, id, "abort")?;
            self.rt.block_on(async {
                let mut reply = self.client.post(url).json(&json!({})).send().await.map_err(|_| unknown())?;
                if !reply.status().is_success() {
                    return Err(unknown());
                }
                let mut bytes = Vec::new();
                while let Some(chunk) = reply.chunk().await.map_err(|_| unknown())? {
                    if bytes.len() + chunk.len() > 8192 {
                        return Err(unknown());
                    }
                    bytes.extend_from_slice(&chunk);
                }
                serde_json::from_slice(&bytes).map_err(|_| unknown())
            })
        })();
        match reply {
            Ok(body) => abort_result(id, &body, &iso(now())),
            Err(error) => (Err(error), None),
        }
    }
}

#[test]
fn an_abort_ack_is_not_a_terminal_event() {
    assert_eq!(unknown().data, Some(json!({"outcome":"unknown","retryable":false})));
    let (result, event) = abort_result("mine", &json!({"success":true}), "now");
    assert_eq!(result.unwrap(), json!({"ok":true,"sessionId":"mine"}));
    let event = event.unwrap();
    assert_eq!(event.kind, EventKind::SessionUpdated);
    assert_eq!(event.native_type.as_deref(), Some("desktop-abort-accepted"));
    assert!(event.status.is_none());
    for body in [json!({"success":true,"session_id":"other"}), json!({}), json!({"success":false})] {
        let (reply, event) = abort_result("mine", &body, "now");
        assert!(!reply.is_ok_and(|r| r["ok"] == true));
        assert!(event.is_none());
    }
}

#[test]
fn transcript_only_formats_the_projected_rows() {
    assert_eq!(transcript(&json!([{"role":"assistant","text":"answer"}])).unwrap(), "assistant: answer");
    assert_eq!(transcript(&json!([])).unwrap(), "");
    assert!(transcript(&Value::Null).is_err());
    assert!(transcript(&json!([{"text":"x".repeat(stdio::MAX as usize)}])).is_err());
}
