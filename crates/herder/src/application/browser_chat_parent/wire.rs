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
        return Err(ParentSinkError {
            code: "browser_chat_rpc_error",
            retry_at: None,
            message: error["message"].as_str().unwrap_or("rpc error").into(),
        });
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
        return Err(ParentSinkError {
            code: "browser_chat_tool_error",
            retry_at: None,
            message: content["error"]["code"]
                .as_str()
                .or_else(|| content["error"]["message"].as_str())
                .unwrap_or("tool error")
                .into(),
        });
    }
    Ok(content)
}
