use super::*;

pub(crate) fn cdp_value(value: Value) -> Result<Value, CdpError> {
    if value.get("exceptionDetails").is_some() {
        return Err(CdpError::Protocol);
    }
    if let Some(result) = value.get("result") {
        if result.get("exceptionDetails").is_some() {
            return Err(CdpError::Protocol);
        }
        if let Some(value) = result.get("value") {
            return Ok(value.clone());
        }
    }
    Ok(value)
}

pub(super) fn tab_id(value: &Value) -> Option<u64> {
    value["tab"]
        .get("tabId")
        .and_then(Value::as_u64)
        .or_else(|| value["tab"].get("id").and_then(Value::as_u64))
        .or_else(|| value["tabId"].as_u64())
        .or_else(|| value["id"].as_u64())
}

pub(super) fn parse_bezbrowser_tab(target: &str) -> Option<u64> {
    target
        .strip_prefix(BEZBROWSER_TAB_PREFIX)
        .or_else(|| target.strip_prefix("extension-tab-"))
        .or_else(|| target.strip_prefix("tab-"))
        .or(Some(target))
        .and_then(|value| value.parse().ok())
}

pub(super) fn lease_id(value: &Value) -> Option<String> {
    value["lease"]["leaseId"]
        .as_str()
        .or_else(|| value["leaseId"].as_str())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

pub(super) fn session_id(value: &Value) -> String {
    value["sessionId"]
        .as_str()
        .or_else(|| value["session_id"].as_str())
        .unwrap_or_default()
        .to_owned()
}
