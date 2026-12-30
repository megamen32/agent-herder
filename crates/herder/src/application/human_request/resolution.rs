pub fn delivery_key(request_id: &str) -> String {
    format!("human-request:{request_id}")
}

/// Neither the opaque provider handle nor a secret answer belongs in the transcript.
pub fn continuation(request_id: &str, session: &str) -> String {
    let args =
        serde_json::json!({"session_ref":session,"request_id":request_id,"include_answer":true});
    format!(
        "Human request {request_id} has been answered. Continue the same task. Read the canonical answer with human_request_get({args})."
    )
}

use rmcp::{
    ErrorData,
    model::{CallToolRequestParams, InputRequiredResult},
};
use serde_json::{Value, json};

pub fn is_interactive(request: &CallToolRequestParams) -> bool {
    let input = Value::Object(request.arguments.clone().unwrap_or_default());
    matches!(
        request.name.as_ref(),
        "human_request" | "human_request_resolve_interactive"
    ) && crate::mcp::catalog::routed_action(request.name.as_ref(), &input).as_deref()
        == Some("resolve_interactive")
}

/// A continuation can carry only the answer reference for the exact authorized request.
pub fn accept_input(request: &mut CallToolRequestParams) -> Result<(), ErrorData> {
    if request.input_responses.is_none() && request.request_state.is_none() {
        return Ok(());
    }
    let invalid = || ErrorData::invalid_params("invalid human request continuation", None);
    let interactive = is_interactive(request);
    let args = request.arguments.as_mut().ok_or_else(invalid)?;
    if !interactive
        || (request.name != "human_request" && args.contains_key("action"))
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

fn provider_config(
    values: &std::collections::HashMap<&str, &str>,
    key: &str,
    environment: Option<&str>,
) -> Option<String> {
    values
        .get(key)
        .copied()
        .into_iter()
        .chain(environment)
        .map(str::trim)
        .find(|v| !v.is_empty())
        .map(str::to_owned)
}

fn from_events(events: &str) -> Option<String> {
    let base = events.trim_end_matches('/').strip_suffix("/v1/events")?;
    Some(format!("{base}/v1/human-requests"))
}

pub(crate) fn provider_reader(file: &str, inherit: bool) -> impl Fn(&str) -> Option<String> + '_ {
    let values: std::collections::HashMap<_, _> = file
        .lines()
        .filter_map(|line| {
            let (k, v) = line.trim().trim_start_matches("export ").split_once('=')?;
            Some((k.trim(), v.trim().trim_matches(['"', '\''])))
        })
        .collect();
    move |key| {
        let environment = if inherit { std::env::var(key).ok() } else { None };
        provider_config(&values, key, environment.as_deref())
    }
}

pub(crate) fn provider_endpoint(get: &impl Fn(&str) -> Option<String>) -> Option<String> {
    get("ASK_HUMAN_URL")
        .or_else(|| get("NOTIFY_CENTER_HUMAN_REQUEST_URL"))
        .or_else(|| from_events(&get("NOTIFY_CENTER_EVENT_URL")?))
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
    // Only the owner's own column, never a reference an agent sent.
    if let Some(text) = record.owner_answer.as_deref() {
        return Ok(Some(text.to_owned()));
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
    let config = provider_reader(&file, true);
    let token = config("NOTIFY_CENTER_TOKEN").ok_or("answer_provider_unavailable")?;
    let endpoint = provider_endpoint(&config).ok_or("answer_provider_unavailable")?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use rmcp::model::{CallToolRequestParams, InputResponses};
    use serde_json::json;
    use std::collections::BTreeMap;
    #[test]
    fn event_endpoint_matches_notice_producer() {
        let bound = provider_reader("export NOTIFY_CENTER_EVENT_URL='https://example.org/v1/events'", false);
        assert_eq!(provider_endpoint(&bound).as_deref(), Some("https://example.org/v1/human-requests"));
        assert_eq!(bound("PATH"), None);
        for (event, expected) in [
            (
                "https://example.org/api/v1/events/",
                Some("https://example.org/api/v1/human-requests"),
            ),
            ("https://example.org/events", None),
        ] {
            assert_eq!(from_events(event).as_deref(), expected);
        }
    }
    #[test]
    fn provider_configuration_falls_back_to_environment_per_key() {
        let values = std::collections::HashMap::from([("OTHER", "value"), ("TOKEN", "file")]);
        assert_eq!(
            provider_config(&values, "TOKEN", Some("env")),
            Some("file".into())
        );
        assert_eq!(
            provider_config(&values, "URL", Some("env")),
            Some("env".into())
        );
        assert_eq!(provider_config(&values, "URL", None), None);
    }

    #[test]
    fn interactive_continuation_accepts_legacy_and_flat_names() {
        for name in ["human_request", "human_request_resolve_interactive"] {
            let mut arguments =
                serde_json::Map::from_iter([("request_id".into(), json!("request-1"))]);
            if name == "human_request" {
                arguments.insert("action".into(), json!("resolve_interactive"));
            }
            let mut request = CallToolRequestParams::new(name)
                .with_arguments(arguments)
                .with_request_state("request-1")
                .with_input_responses(InputResponses::from(BTreeMap::from([(
                    "resolution".into(),
                    json!({"action":"accept","content":{"resolution_ref":"ref-1"}}),
                )])));
            assert!(is_interactive(&request));
            accept_input(&mut request).unwrap();
            assert_eq!(
                request.arguments.as_ref().unwrap()["resolution_ref"],
                "ref-1"
            );
        }
    }
}
