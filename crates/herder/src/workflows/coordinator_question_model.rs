//! Evidence from the authorized message read of the child that asked.
use super::*;

const BINDING: &[&str] = &[
    "turn_id",
    "delivery_key",
    "native_session_id",
    "session_ref",
    "instance",
    "child_instance",
];

fn receipt(dispatch: &Value, messages: &Value) -> Option<Value> {
    if dispatch["remote"] != true
        || dispatch["dispatched"] != true
        || dispatch["instance"] != dispatch["child_instance"]
        || !matches!(dispatch["harness"].as_str(), Some("" | "fast-agent"))
        || messages["session_ref"] != dispatch["session_ref"]
        || messages["native_session_id"] != dispatch["native_session_id"]
    {
        return None;
    }
    let turn = dispatch["turn_id"].as_str()?;
    let prompt = super::remote_poll::receipt_message_id(turn)?;
    let message = dispatch["question"]["message_id"]
        .as_str()
        .filter(|id| !id.is_empty())?;
    let rows = messages["page"]["messages"].as_array()?;
    let unique_row = |id: &str| {
        let mut matches = rows.iter().enumerate().filter(|(_, row)| row["id"] == id);
        let row = matches.next()?;
        matches.next().is_none().then_some(row)
    };
    let (start, user) = unique_row(&prompt)?;
    let (end, answer) = unique_row(message)?;
    if start >= end
        || user["role"] != "user"
        || user["nativeMessageId"] != prompt
        || user["inputId"] != dispatch["delivery_key"]
        || user["sessionId"] != dispatch["native_session_id"]
        || answer["sessionId"] != dispatch["native_session_id"]
        || answer["role"] != "assistant"
        || answer["endTurn"] != true
        || answer["completionStatus"] != "finished_successfully"
        || rows[start + 1..end].iter().any(|row| row["role"] == "user")
    {
        return None;
    }
    let reported = &answer["observedModel"];
    let model = reported["model"].as_str()?;
    if reported["harness"] != "fast-agent" || !model.starts_with("opencodex/") {
        return None;
    }
    let mut receipt = json!({
        "model":model, "message_id":message, "harness":"fast-agent", "remote":true
    });
    for field in BINDING {
        receipt[*field] = json!(dispatch[*field]
            .as_str()
            .filter(|value| !value.is_empty())?);
    }
    Some(receipt)
}

impl WorkflowApplication {
    pub(super) async fn observe_coordinator_question_model(
        &self,
        id: &str,
        key: &str,
        dispatch: &Value,
        host: &WorkflowHost,
    ) {
        if dispatch["remote"] != true
            || dispatch["actual_model_receipt"].is_object()
            || !matches!(dispatch["harness"].as_str(), Some("" | "fast-agent"))
        {
            return;
        }
        let (Some(port), Some(session_ref)) = (FLEET.get(), dispatch["session_ref"].as_str())
        else {
            return;
        };
        let request = catalog::Request::Session(catalog::Session::Messages {
            session_ref: session_ref.into(),
            cursor: None,
            last: Some(50),
        });
        let Ok(Some(response)) =
            tokio::time::timeout(Duration::from_secs(5), port.call(&host.identity, request)).await
        else {
            return;
        };
        if response.is_error == Some(true) {
            return;
        }
        let Some(receipt) = response
            .structured_content
            .as_ref()
            .and_then(|page| receipt(dispatch, page))
        else {
            return;
        };
        let _ = self.jobs.update(id, |job| {
            if !questions::current(job, key, dispatch) {
                return;
            }
            let current =
                &mut job.result.as_mut().expect("pending question has a result")["dispatch"][key];
            if BINDING
                .iter()
                .any(|field| current[*field] != dispatch[*field])
                || current["harness"] != dispatch["harness"]
                || current["remote"] != true
                || current["dispatched"] != true
                || current["question"]["message_id"] != receipt["message_id"]
            {
                return;
            }
            current["actual_model"] = receipt["model"].clone();
            current["actual_model_receipt"] = receipt;
        });
    }
}

#[test]
fn observation_requires_the_exact_fast_agent_prompt_answer_and_session() {
    let dispatch = json!({
        "remote":true,"dispatched":true,"harness":"","instance":"fast-agent-local",
        "child_instance":"fast-agent-local","session_ref":"session:a","native_session_id":"native",
        "delivery_key":"delivery","turn_id":r#"ahap-receipt:v1:{"kind":"message","native_id":"prompt"}"#,
        "question":{"message_id":"answer"},"model":"opencodex/maha/gpt-6.2-sol-medium"
    });
    let messages = json!({"session_ref":"session:a","native_session_id":"native","page":{"messages":[
        {"id":"prompt","nativeMessageId":"prompt","sessionId":"native","inputId":"delivery","role":"user"},
        {"id":"answer","sessionId":"native","role":"assistant","endTurn":true,
         "completionStatus":"finished_successfully","observedModel":{"harness":"fast-agent","model":"opencodex/main/gpt-6.2-sol"}}
    ]}});
    assert_eq!(
        receipt(&dispatch, &messages).unwrap()["model"],
        "opencodex/main/gpt-6.2-sol"
    );
    for path in [
        "/native_session_id",
        "/session_ref",
        "/page/messages/0/inputId",
        "/page/messages/1/id",
        "/page/messages/1/observedModel",
        "/page/messages/1/sessionId",
    ] {
        let mut other = messages.clone();
        *other.pointer_mut(path).unwrap() = Value::Null;
        assert!(receipt(&dispatch, &other).is_none(), "{path}");
    }
    let mut later = messages;
    later["page"]["messages"]
        .as_array_mut()
        .unwrap()
        .insert(1, json!({"id":"later","role":"user"}));
    assert!(receipt(&dispatch, &later).is_none());
}
