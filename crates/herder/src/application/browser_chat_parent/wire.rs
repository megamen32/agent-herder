use super::*;


pub fn lease_from_claim(
    claim: &Value,
    browser_id: &str,
    tab_id: u64,
) -> Result<Lease, ParentSinkError> {
    claim["leaseId"]
        .as_str()
        .filter(|id| !id.is_empty())
        .map(|lease_id| Lease {
            browser_id: browser_id.into(),
            tab_id,
            lease_id: lease_id.into(),
        })
        .ok_or(ParentSinkError::unknown("browser_chat_claim_failed"))
}

/// Script that reports the composer without changing the page.
pub fn composer_probe(selector: &str) -> String {
    let selector = serde_json::to_string(selector).expect("string");
    format!(
        "(()=>{{const e=document.querySelector({selector});\
         return e?{{found:true,text:e.innerText}}:{{found:false,text:''}}}})()"
    )
}

/// Script that focuses the composer, so key events reach it.
pub fn composer_focus(selector: &str) -> String {
    let selector = serde_json::to_string(selector).expect("string");
    format!(
        "(()=>{{const e=document.querySelector({selector});\
         if(!e)return false;e.focus();return document.activeElement===e}})()"
    )
}

pub fn read_composer(evaluated: &Value) -> Composer {
    let value = &evaluated["result"]["value"];
    match (value["found"].as_bool(), value["text"].as_str()) {
        (Some(true), Some(text)) if text.trim().is_empty() => Composer::Empty,
        (Some(true), Some(text)) => Composer::Busy(text.trim_end().to_owned()),
        (Some(true), None) => Composer::Busy(String::new()),
        _ => Composer::Missing,
    }
}

/// The keys that put `message` into the composer and send it. Line breaks
/// become Shift+Enter, because a bare Enter would send a partial message.
pub fn keystrokes(message: &str) -> Vec<Keystroke> {
    typing(message)
        .into_iter()
        .chain(std::iter::once(Keystroke::Send))
        .collect()
}

/// The keys that put `text` into the composer without sending it.
pub fn typing(text: &str) -> Vec<Keystroke> {
    let lines: Vec<&str> = text.trim_end().split('\n').collect();
    lines
        .iter()
        .enumerate()
        .flat_map(|(index, line)| {
            let line = line.trim_end_matches('\r');
            let text = (!line.is_empty()).then(|| Keystroke::Type(line.to_owned()));
            let newline = (index + 1 < lines.len()).then_some(Keystroke::NewLine);
            text.into_iter().chain(newline)
        })
        .collect()
}

/// The tab and lease that `browser_tabs` create returned:
/// `{tab: {tabId|id}, lease: {leaseId}}`.
pub fn created_lease(created: &Value, browser_id: &str) -> Option<Lease> {
    let tab_id = created["tab"]["tabId"]
        .as_u64()
        .or_else(|| created["tab"]["id"].as_u64())
        .or_else(|| created["lease"]["tabId"].as_u64())?;
    let lease_id = created["lease"]["leaseId"]
        .as_str()
        .filter(|id| !id.is_empty())?;
    Some(Lease {
        browser_id: browser_id.into(),
        tab_id,
        lease_id: lease_id.into(),
    })
}

/// The MCP call for one keystroke. Only the first `Type` names the selector:
/// it focuses the composer, and later input goes to the focused caret.
pub fn keystroke_call(
    lease: &Lease,
    stroke: &Keystroke,
    selector: Option<&str>,
) -> (&'static str, Value) {
    let mut args = lease_args(lease);
    let tool = match stroke {
        Keystroke::Type(text) => {
            args["text"] = json!(text);
            if let Some(selector) = selector {
                args["selector"] = json!(selector);
            }
            "browser_type"
        }
        Keystroke::NewLine | Keystroke::Send => {
            args["key"] = json!("Enter");
            args["code"] = json!("Enter");
            if *stroke == Keystroke::NewLine {
                args["modifiers"] = json!(SHIFT);
            }
            "browser_key"
        }
    };
    (tool, args)
}

pub fn lease_args(lease: &Lease) -> Value {
    json!({"browserId": lease.browser_id, "tabId": lease.tab_id, "leaseId": lease.lease_id})
}

pub fn receipt(session: &str, lease: &Lease) -> Value {
    json!({
        "ok": true,
        "session_id": session,
        "transport": "bezbrowser",
        "browser_id": lease.browser_id,
        "tab_id": lease.tab_id,
    })
}

/// Cooldown refusals of the owner or the bridge. Only these carry their `retry_after_ms` onward.
const COOLDOWN_CODES: [&str; 2] = ["owner_read_cooling_down", "rate_limited"];

/// Pure: the bridge error of a failed tool result. An owner refusal names its code at the top level
/// (`code`, `retry_after_ms`); a tool error names `error.code` or `error.message`. The retry is kept
/// only for a cooldown code.
pub fn tool_error(content: &Value) -> ParentSinkError {
    let owner = content["code"].as_str();
    let retry_after_ms = owner.filter(|code| COOLDOWN_CODES.contains(code)).and(content["retry_after_ms"].as_u64());
    // A command to a tab that is gone answers with Chrome's own words (`CHROME_ERROR`, "No tab with id: N."), a claim with
    // `TAB_NOT_FOUND`: both are the same fact (live 24.12: the window was closed and the runner never learned that its tabs
    // were gone, because only the second kind was known).
    let gone = content["error"]["code"] == "CHROME_ERROR" && content["error"]["message"].as_str().is_some_and(|text| text.starts_with("No tab with id"));
    ParentSinkError {
        code: "browser_chat_tool_error",
        retry_at: None,
        retry_after_ms,
        message: if gone { "TAB_NOT_FOUND" } else {
            content["error"]["code"]
                .as_str()
                .or_else(|| content["error"]["message"].as_str())
                .or(owner)
                .unwrap_or("tool error")
        }
        .into(),
    }
}

/// Pure: the bridge error of a JSON-RPC error object. A rate limit names its retry in `data`.
pub fn rpc_error(error: &Value) -> ParentSinkError {
    let retry_after_ms = error["data"]["error"]
        .as_str()
        .filter(|code| COOLDOWN_CODES.contains(code))
        .and(error["data"]["retry_after_ms"].as_u64());
    ParentSinkError {
        code: "browser_chat_rpc_error",
        retry_at: None,
        retry_after_ms,
        message: error["message"].as_str().unwrap_or("rpc error").into(),
    }
}

/// The result of one JSON-RPC `tools/call`, from either a JSON body or a
/// Streamable HTTP event stream.
pub fn parse_tool_response(body: &str) -> Result<Value, ParentSinkError> {
    let message: Value = serde_json::from_str(body.trim()).or_else(|_| {
        body.lines()
            .filter_map(|line| line.strip_prefix("data:"))
            .filter_map(|data| serde_json::from_str::<Value>(data.trim()).ok())
            .find(|message| message.get("result").is_some() || message.get("error").is_some())
            .ok_or(ParentSinkError::unknown("browser_chat_invalid_response"))
    })?;
    if let Some(error) = message.get("error") {
        return Err(rpc_error(error));
    }
    let result = &message["result"];
    let content = result
        .get("structuredContent")
        .cloned()
        .or_else(|| {
            result["content"][0]["text"]
                .as_str()
                .and_then(|text| serde_json::from_str(text).ok())
        })
        .unwrap_or(Value::Null);
    if result["isError"] == true || content.get("error").is_some() {
        return Err(tool_error(&content));
    }
    Ok(content)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn failed(structured: Value) -> Result<Value, ParentSinkError> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "result": {"isError": true, "structuredContent": structured.clone(),
            "content": [{"type": "text", "text": structured.to_string()}]}});
        parse_tool_response(&body.to_string())
    }

    #[test]
    fn autopilot_wire_owner_refusals_keep_their_code_and_only_a_cooldown_keeps_its_retry() {
        let cooldown = json!({"code": "owner_read_cooling_down", "owner": "a", "stage": "owner", "error": "cooling_down",
            "effect": "none", "retry_after_ms": 240_000, "message": "Owner reads are cooling down"});
        let queue_full = json!({"code": "owner_queue_full", "owner": null, "stage": "queue", "error": "full",
            "effect": "none", "retry_after_ms": 250, "message": "Owner queue is full"});
        let no_retry = json!({"code": "owner_read_cooling_down", "owner": "a", "stage": "owner", "error": "cooling_down", "effect": "none"});
        let tab_missing = json!({"error": {"code": "TAB_NOT_FOUND"}});
        let tab_gone = json!({"error": {"code": "CHROME_ERROR", "message": "No tab with id: 895859061."}});
        let other_chrome = json!({"error": {"code": "CHROME_ERROR", "message": "Cannot access a chrome:// URL"}});
        let cases = [
            (cooldown, Some(240_000), "owner_read_cooling_down"),
            (queue_full, None, "owner_queue_full"),
            (no_retry, None, "owner_read_cooling_down"),
            (tab_missing, None, "TAB_NOT_FOUND"),
            (tab_gone, None, "TAB_NOT_FOUND"),
            (other_chrome, None, "CHROME_ERROR"),
        ];
        for (structured, retry, message) in cases {
            let error = failed(structured.clone()).unwrap_err();
            assert_eq!(error.retry_after_ms, retry, "{structured}");
            assert_eq!(error.message, message, "{structured}");
            assert_eq!(error.code, "browser_chat_tool_error", "{structured}");
        }
    }

    #[test]
    fn autopilot_wire_rpc_rate_limit_keeps_its_retry() {
        let body = json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "provider rate limit",
            "data": {"error": "rate_limited", "retry_after_ms": 4_200}}});
        let error = parse_tool_response(&body.to_string()).unwrap_err();
        assert_eq!((error.code, error.retry_after_ms), ("browser_chat_rpc_error", Some(4_200)));
        let plain = json!({"jsonrpc": "2.0", "id": 1, "error": {"code": -32000, "message": "nope"}});
        assert_eq!(parse_tool_response(&plain.to_string()).unwrap_err().retry_after_ms, None);
    }
}
