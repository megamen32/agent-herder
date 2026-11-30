pub fn delivery_key(request_id: &str) -> String {
    format!("human-request:{request_id}")
}

/// Neither the opaque provider handle nor a secret answer belongs in the transcript.
pub fn continuation(request_id: &str, session: &str) -> String {
    let args = serde_json::json!({"action":"get","session_ref":session,"request_id":request_id,"include_answer":true});
    format!(
        "Human request {request_id} has been answered. Continue the same task. Read the canonical answer with human_request({args})."
    )
}

use rmcp::{
    ErrorData,
    model::{CallToolRequestParams, InputRequiredResult},
};
use serde_json::{Value, json};

/// A continuation can carry only the answer reference for the exact authorized request.
pub fn accept_input(request: &mut CallToolRequestParams) -> Result<(), ErrorData> {
    if request.input_responses.is_none() && request.request_state.is_none() {
        return Ok(());
    }
    let invalid = || ErrorData::invalid_params("invalid human request continuation", None);
    let args = request.arguments.as_mut().ok_or_else(invalid)?;
    if request.name != "human_request"
        || args.get("action") != Some(&json!("resolve_interactive"))
        || args.contains_key("resolution_ref")
    {
        return Err(invalid());
    }
    let id = args
        .get("request_id")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    if request.request_state.as_deref() != Some(id) {
        return Err(invalid());
    }
    let responses = request.input_responses.as_ref().ok_or_else(invalid)?;
    let answer = responses.get("resolution").ok_or_else(invalid)?;
    if responses.len() != 1 || answer["action"] != "accept" {
        return Err(invalid());
    }
    let reference = answer["content"]["resolution_ref"]
        .as_str()
        .ok_or_else(invalid)?;
    args.insert("resolution_ref".into(), json!(reference));
    Ok(())
}

pub fn elicit(id: &str) -> Result<InputRequiredResult, ErrorData> {
    serde_json::from_value(json!({"resultType":"input_required","requestState":id,
        "inputRequests":{"resolution":{"method":"elicitation/create","params":{
            "mode":"form","message":"Provide the opaque result reference for this human request.",
            "requestedSchema":{"type":"object","properties":{"resolution_ref":{"type":"string","minLength":1,"maxLength":512}},"required":["resolution_ref"]}}}}}))
        .map_err(|_|ErrorData::internal_error("invalid elicitation schema",None))
}

/// Fetch only a resolved non-secret answer from the owner-configured Notice producer.
/// Provider outages leave request metadata and the native receipt readable.
pub async fn notice_answer(
    record: &super::Record,
    harness: &str,
    native_id: &str,
    cwd: Option<&str>,
) -> super::Result<Option<String>> {
    if record.question.kind != super::Kind::User {
        return Err("protected_answer_channel");
    }
    let Some(reference) = record.resolution_ref.as_deref() else {
        return Ok(None);
    };
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let configured = std::env::var_os("ASK_HUMAN_ENV_FILE").map(std::path::PathBuf::from);
    let file = home
        .and_then(|home| {
            std::fs::read_to_string(
                home.join(configured.unwrap_or_else(|| ".config/ask-human/env".into())),
            )
            .ok()
        })
        .unwrap_or_default();
    let values: std::collections::HashMap<_, _> = file
        .lines()
        .filter_map(|line| {
            let (k, v) = line.trim().trim_start_matches("export ").split_once('=')?;
            Some((k.trim(), v.trim().trim_matches(['"', '\''])))
        })
        .collect();
    let config = |key: &str| {
        if values.is_empty() {
            std::env::var(key).ok()
        } else {
            values.get(key).map(|s| s.to_string())
        }
    };
    let token = config("NOTIFY_CENTER_TOKEN").ok_or("answer_provider_unavailable")?;
    let endpoint = config("ASK_HUMAN_URL")
        .or_else(|| config("NOTIFY_CENTER_HUMAN_REQUEST_URL"))
        .ok_or("answer_provider_unavailable")?;
    let mut url = reqwest::Url::parse(&endpoint).map_err(|_| "answer_provider_unavailable")?;
    if !url
        .path()
        .trim_end_matches('/')
        .ends_with("/v1/human-requests")
    {
        return Err("answer_provider_unavailable");
    }
    url.set_query(None);
    url.set_fragment(None);
    url.path_segments_mut()
        .map_err(|_| "answer_provider_unavailable")?
        .pop_if_empty()
        .push(&record.request_id)
        .push("result");
    let response = reqwest::Client::new()
        .get(url)
        .bearer_auth(token)
        .timeout(std::time::Duration::from_secs(10))
        .send()
        .await
        .map_err(|_| "answer_provider_unavailable")?;
    if response.status() == reqwest::StatusCode::CONFLICT {
        return Ok(None);
    }
    let result: Value = response
        .error_for_status()
        .map_err(|_| "answer_provider_unavailable")?
        .json()
        .await
        .map_err(|_| "answer_provider_unavailable")?;
    if result["schema"] != "ask_human.result.v1"
        || result["state"] != "resolved"
        || result["kind"] != "user"
        || result["request_id"] != record.request_id
        || result["result_ref"] != reference
        || result["native"]["harness"] != harness
        || result["native"]["session_id"] != native_id
        || result["native"]["cwd"].as_str() != cwd
    {
        return Err("answer_binding_mismatch");
    }
    Ok(Some(
        result["answer"]
            .as_str()
            .filter(|v| !v.trim().is_empty())
            .ok_or("answer_binding_mismatch")?
            .to_owned(),
    ))
}
