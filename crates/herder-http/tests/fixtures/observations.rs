//! Keep curl in the measured path to match the launcher's existing requests.
use serde_json::{Value, json};
use std::{
    process::Command,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type Window = (String, u64, u64);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curl_requires_success_status_and_json() {
        assert_eq!(
            parse_http(true, b"{\n\"ok\":true}\n200").unwrap(),
            json!({"ok":true})
        );
        for (success, bytes) in [
            (false, "{}\n200"),
            (true, "{}\n503"),
            (true, "{\n200"),
            (true, "{}"),
        ] {
            assert!(parse_http(success, bytes.as_bytes()).is_err(), "{bytes}");
        }
    }

    #[test]
    fn mcp_requires_a_successful_structured_result() {
        for result in [
            json!({"structuredContent":{"ok":true}}),
            json!({"isError":false,"structuredContent":{"ok":true}}),
        ] {
            assert_eq!(
                parse_mcp(&json!({"result":result})).unwrap(),
                json!({"ok":true})
            );
        }
        for response in [
            json!({"result":{"isError":true,"structuredContent":{}}}),
            json!({"result":{"isError":"false","structuredContent":{}}}),
            json!({"error":{},"result":{"structuredContent":{}}}),
            json!({"result":{}}),
            json!({"result":{"structuredContent":null}}),
        ] {
            assert!(parse_mcp(&response).is_err(), "{response}");
        }
    }
}

fn request(url: &str, tool: Option<(&str, Value)>) -> Result<Value> {
    let mut curl = Command::new("curl");
    curl.args([
        "-q",
        "-sS",
        "--noproxy",
        "*",
        "--max-time",
        "25",
        "-w",
        "\n%{http_code}",
    ]);
    if let Some((name, args)) = tool {
        let body = json!({"jsonrpc":"2.0", "id":1,"method":"tools/call",
        "params":{"name":name,"arguments":args,"_meta":{
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":{},
            "io.modelcontextprotocol/clientInfo":{"name":"http-fixture","version":"1"}
        }}});
        curl.args([
            "-H",
            "Content-Type: application/json",
            "-H",
            "Accept: application/json, text/event-stream",
            "-H",
            "MCP-Protocol-Version: 2026-07-28",
            "-H",
            "Mcp-Method: tools/call",
            "-H",
            &format!("Mcp-Name: {name}"),
            "--data-binary",
            &body.to_string(),
        ]);
    }
    let output = curl.arg(url).output()?;
    parse_http(output.status.success(), &output.stdout).map_err(|e| format!("{url}: {e}").into())
}

fn parse_http(success: bool, bytes: &[u8]) -> Result<Value> {
    if !success {
        return Err("curl failed".into());
    }
    let (body, status) = std::str::from_utf8(bytes)?
        .rsplit_once('\n')
        .ok_or("missing status")?;
    if status != "200" {
        return Err(format!("unexpected HTTP status {status}").into());
    }
    Ok(serde_json::from_str(body)?)
}

fn tool(base: &str, name: &str, args: Value) -> Result<Value> {
    let response = request(&format!("{base}/mcp"), Some((name, args)))?;
    parse_mcp(&response).map_err(|e| format!("{name}: {e}").into())
}

fn parse_mcp(response: &Value) -> Result<Value> {
    if response.get("error").is_some()
        || !matches!(
            response["result"].get("isError"),
            None | Some(Value::Bool(false))
        )
    {
        return Err("MCP tool error".into());
    }
    Ok(response["result"]
        .get("structuredContent")
        .filter(|value| value.is_object())
        .ok_or("missing MCP result")?
        .clone())
}

fn measure(
    windows: &mut Vec<Window>,
    label: &str,
    call: impl FnOnce() -> Result<Value>,
) -> Result<Value> {
    let wall = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    };
    let lo = wall();
    let start = Instant::now();
    let value = call()?;
    let ms = start.elapsed().as_secs_f64() * 1000.;
    windows.push((label.into(), lo, wall()));
    println!("POPULATED_LIST_MS {label}={ms:.1}");
    Ok(value)
}

pub(super) fn exercise(base: &str, current_ref: Value) -> Result<Vec<Window>> {
    let address: std::net::SocketAddr = base
        .strip_prefix("http://")
        .ok_or("expected loopback HTTP")?
        .parse()?;
    assert!(address.ip().is_loopback());
    let older_ref = tool(
        base,
        "session_create",
        json!({"instance_ref":"fixture", "request_key":"http-create-old", "prompt":"older"}),
    )?;
    let history = |id: &str| {
        request(
            &format!("{base}/api/sessions/chatgpt/{id}/details?limit=100"),
            None,
        )
    };
    let older = history("http-session-2")?;
    let current = history("http-session")?;
    let mut windows = vec![];
    let native = measure(&mut windows, "native", || {
        tool(base, "session_list", json!({}))
    })?;
    let mut page = |label: &str, query: &str| {
        measure(&mut windows, label, || {
            request(&format!("{base}/api/fleet/chats?{query}"), None)
        })
    };
    let recent = page("recent_http", "scope=recent&limit=1")?;
    let all = "scope=all&sort=title&limit=1";
    let first = page("all_page1_http", all)?;
    let cursor = first["nextCursor"].as_str().ok_or("missing first cursor")?;
    let mut url = reqwest::Url::parse(&format!("{base}/api/fleet/chats?{all}"))?;
    url.query_pairs_mut().append_pair("cursor", cursor);
    let second = page("all_page2_http", url.query().unwrap())?;
    let rows = request(
        &format!("{base}/api/sessions?quick=1&status=idle&limit=2"),
        None,
    )?;
    super::check_http(
        &json!({"currentRef":current_ref,"olderRef":older_ref["create"]["session_ref"],
        "current":current,"older":older,"native":native,"recent":recent,"first":first,"second":second,"rows":rows}),
    );
    Ok(windows)
}
