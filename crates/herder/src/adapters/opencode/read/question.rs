use super::*;
use crate::workflows::{ChildQuestion, NativeQuestion};
use serde_json::Value;

fn identifier(value: &Value) -> Option<String> {
    let id = value.as_str()?;
    (!id.is_empty() && id.len() <= 256 && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-'))
        .then(|| id.to_owned())
}

/// Pure: only a single supported model question for this active assistant row.
/// Other forms, multi-field/multiselect forms and ambiguous results stay with the human.
fn question(body: &Value, session: &str, message: &str) -> Option<NativeQuestion> {
    let [form] = body["data"].as_array()?.as_slice() else { return None };
    let tool = &form["metadata"]["tool"];
    if form["sessionID"] != session || form["metadata"]["kind"] != "question"
        || tool["messageID"] != message { return None; }
    let [field] = form["fields"].as_array()?.as_slice() else { return None };
    if field["key"] != "q0" || field["type"] != "string" || field["custom"] != true {
        return None;
    }
    let text = field["description"].as_str()?.trim();
    if text.is_empty() || text.len() > 4096 { return None; }
    let choices = field["options"].as_array()?;
    if choices.len() > 20 { return None; }
    let options = choices.iter().map(|option| {
        let label = option["label"].as_str()?;
        (!label.is_empty() && label.len() <= 256 && option["value"] == label)
            .then(|| label.to_owned())
    }).collect::<Option<Vec<_>>>()?;
    Some(NativeQuestion {
        form_id: identifier(&form["id"])?,
        field_key: "q0".into(),
        message_id: identifier(&tool["messageID"])?,
        tool_id: identifier(&tool["id"])?,
        question: ChildQuestion { question: text.to_owned(), options },
    })
}

impl OpenCodeSessionReader {
    /// Bounded read only; never replies, cancels or reads permission requests.
    pub async fn pending_workflow_question(&self, address: &SessionAddress, message: &str) -> Option<NativeQuestion> {
        self.validate_address(address).ok()?;
        let path = format!("/api/session/{}/form", address.native_session_id);
        let read = async {
            let mut response = self.connection.request("herder-workflow-question", Method::GET, &path)
                .ok()?.send().await.ok()?;
            if !response.status().is_success() { return None; }
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await.ok()? {
                if bytes.len() + chunk.len() > 64 * 1024 { return None; }
                bytes.extend_from_slice(&chunk);
            }
            let body: Value = serde_json::from_slice(&bytes).ok()?;
            question(&body, &address.native_session_id, message)
        };
        tokio::time::timeout(std::time::Duration::from_secs(2), read).await.ok().flatten()
    }
}
