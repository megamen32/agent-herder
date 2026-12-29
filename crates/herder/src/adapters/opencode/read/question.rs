use super::*;
use crate::workflows::{ChildQuestion, FormReply, NativeQuestion};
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
    pub async fn owner_forms(&self, directory:&str)->Option<Vec<Value>> {
        let mut url=self.connection.endpoint().clone();
        url.query_pairs_mut().append_pair("location[directory]",directory);
        let path=format!("/api/form?{}",url.query()?);
        let response=self.connection.request("owner-forms",Method::GET,&path).ok()?.send().await.ok()?;
        if !response.status().is_success(){return None;}
        let mut body:Value=serde_json::from_slice(&response.bounded_bytes(2*1024*1024).await?).ok()?;
        if body["location"]["directory"].as_str().is_some_and(|d|d!=directory){return None;}
        body["data"].take().as_array().cloned()
    }

    pub async fn reply_owner_form(&self, session:&str, form:&str, answer:Value)->Option<u16>{
        let session=identifier(&Value::from(session))?;
        let form=identifier(&Value::from(form))?;
        let path=format!("/api/session/{session}/form/{form}/reply");
        let request=self.connection.request("owner-form-answer",Method::POST,&path).ok()?;
        Some(request.json(&serde_json::json!({"answer":answer})).send().await.ok()?.status().as_u16())
    }

    /// Bounded read only; never replies, cancels or reads permission requests.
    pub async fn pending_workflow_question(&self, address: &SessionAddress, message: &str) -> Option<NativeQuestion> {
        self.validate_address(address).ok()?;
        let path = format!("/api/session/{}/form", address.native_session_id);
        let read = async {
            let response = self.connection.request("herder-workflow-question", Method::GET, &path)
                .ok()?.send().await.ok()?;
            if !response.status().is_success() { return None; }
            let bytes = response.bounded_bytes(64 * 1024).await?;
            let body: Value = serde_json::from_slice(&bytes).ok()?;
            question(&body, &address.native_session_id, message)
        };
        tokio::time::timeout(std::time::Duration::from_secs(2), read).await.ok().flatten()
    }
}

impl OpenCodeSessionReader {
    /// Puts one answer into an open form. OpenCode takes only the first one, so
    /// trying again after an unknown outcome cannot answer twice.
    pub async fn answer_question(&self, address: &SessionAddress, form: &str, field: &str, text: &str) -> FormReply {
        if self.validate_address(address).is_err() { return FormReply::Closed; }
        let path = format!("/api/session/{}/form/{form}/reply", address.native_session_id);
        let mut answer = serde_json::Map::new();
        answer.insert(field.into(), Value::from(text));
        let Ok(request) = self.connection.request("herder-workflow-answer", Method::POST, &path) else {
            return FormReply::Closed;
        };
        match request.json(&serde_json::json!({"answer": answer})).send().await {
            Ok(response) => reply_of(response.status().as_u16()),
            Err(_) => FormReply::Unknown,
        }
    }
}

fn reply_of(status: u16) -> FormReply {
    match status {
        200..=299 => FormReply::Answered,
        // Bad answer, no such form, already settled. Any other refusal is about the caller, not the form.
        400 | 404 | 409 | 422 => FormReply::Closed,
        _ => FormReply::Unknown,
    }
}

#[test]
fn a_refused_answer_is_final_and_a_server_error_is_not() {
    for (status, reply) in [(204, FormReply::Answered), (404, FormReply::Closed), (409, FormReply::Closed), (401, FormReply::Unknown),
        (429, FormReply::Unknown), (503, FormReply::Unknown)] {
        assert_eq!(reply_of(status), reply, "{status}");
    }
}

#[test]
fn rejects_forms_that_are_not_one_exact_working_question() {
    let form = serde_json::json!({"id":"form_a","sessionID":"ses_a","metadata":{"kind":"question","tool":{"messageID":"msg_a","id":"tool_a"}},
        "fields":[{"key":"q0","description":"Choose a color","type":"string","custom":true,"options":[{"label":"blue","value":"blue"}]}]});
    let parse = |form: Value| question(&serde_json::json!({"data":[form]}), "ses_a", "msg_a");
    assert_eq!(parse(form.clone()).unwrap().question.options, ["blue"]);
    for (path, value) in [
        ("/sessionID", serde_json::json!("ses_b")),
        ("/metadata/kind", serde_json::json!("permission")),
        ("/metadata/tool/messageID", serde_json::json!("msg_b")),
        ("/metadata/tool/id", serde_json::json!("")),
        ("/fields/0/type", serde_json::json!("multiselect")),
        ("/fields/0/custom", serde_json::json!(false)),
        ("/fields", serde_json::json!([{},{}])),
    ] {
        let mut other = form.clone();
        *other.pointer_mut(path).unwrap() = value;
        assert!(parse(other).is_none(), "{path}");
    }
    assert!(question(&serde_json::json!({"data":[form.clone(),form]}), "ses_a", "msg_a").is_none());
}
