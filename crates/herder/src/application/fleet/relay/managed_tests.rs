use super::*;
use std::{
    io::{Read, Write},
    net::TcpListener,
};

#[tokio::test]
async fn managed_descriptor_and_sse_use_authenticated_header_only_binding() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let target = "mcp:shell:fixture:child";
    let binding = "a".repeat(64);
    let expected_path = "/connection/bound.bWNwOnNoZWxsOmZpeHR1cmU6Y2hpbGQ/mcp";
    let server_binding = binding.clone();
    let server = std::thread::spawn(move || {
        for step in 0..4 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buf = [0; 4096];
            let header_end = loop {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
                if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let raw_headers = String::from_utf8(bytes[..header_end].to_vec()).unwrap();
            let headers = raw_headers.to_lowercase();
            assert!(headers.contains("authorization: bearer fixture-owner\r\n"));
            let length: usize = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while bytes.len() < header_end + length {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
            }
            let request: Value =
                serde_json::from_slice(&bytes[header_end..header_end + length]).unwrap();
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            let body = match step {
                0 => json!({"jsonrpc":"2.0","id":id,"result":{}}).to_string(),
                1 => String::new(),
                2 => {
                    assert_eq!(request["params"]["name"], "discover");
                    assert_eq!(
                        request["params"]["arguments"],
                        json!({"query":target,"detail":"full"})
                    );
                    json!({"jsonrpc":"2.0","id":id,"result":{"structuredContent":{"servers":[{"server_id":target,"meta":{"parent_server_id":"shell:fixture","child_ref":"child"},"managed_connection":{"target":target,"endpoint":expected_path,"binding_generation":server_binding}}]}}}).to_string()
                }
                _ => {
                    assert!(raw_headers.starts_with(&format!("POST {expected_path} HTTP/1.1\r\n")));
                    assert!(!headers.lines().next().unwrap().contains(&server_binding));
                    assert!(headers.contains(&format!(
                        "gptadmin-connection-binding: {server_binding}\r\n"
                    )));
                    assert!(headers.contains("mcp-method: subscriptions/listen\r\n"));
                    assert!(headers.contains("mcp-protocol-version: 2026-07-28\r\n"));
                    assert_eq!(
                        request["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["version"],
                        env!("CARGO_PKG_VERSION")
                    );
                    format!(
                        "data: {}\n\ndata: {}\n\n",
                        json!({"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":{"notifications":{"resourceSubscriptions":["fixture://inbox"]},"_meta":{"io.modelcontextprotocol/subscriptionId":id}}}),
                        json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":"fixture://inbox","_meta":{"io.modelcontextprotocol/subscriptionId":id}}})
                    )
                }
            };
            let content_type = if step == 3 {
                "text/event-stream"
            } else {
                "application/json"
            };
            write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        HeaderValue::from_static("Bearer fixture-owner"),
    );
    let relay = Relay::new(
        Url::parse(&format!("http://{address}/mcp")).unwrap(),
        headers,
    )
    .unwrap();
    let descriptor = relay.managed_descriptor(target).await.unwrap();
    let mut stream = relay
        .managed_listen(&descriptor, "fixture://inbox")
        .await
        .unwrap();
    assert_eq!(stream.next_update().await.unwrap(), "fixture://inbox");
    server.join().unwrap();
}

#[test]
fn managed_descriptor_rejects_noncanonical_rows_and_digest_in_path() {
    let target = "mcp:shell:fixture:child";
    let path = "/connection/bound.bWNwOnNoZWxsOmZpeHR1cmU6Y2hpbGQ/mcp";
    let binding = "a".repeat(64);
    let row = json!({"server_id":target,"meta":{"parent_server_id":"shell:fixture","child_ref":"child"},"managed_connection":{"target":target,"endpoint":path,"binding_generation":binding}});
    let origin = Url::parse("https://owner.gptadmin.bezrabotnyi.com/mcp").unwrap();
    assert!(
        validate_managed_descriptor(&origin, target, &json!({"servers":[row.clone()]})).is_ok()
    );
    for bad in [
        format!("{path}?binding={binding}"),
        path.replace("/mcp", &format!(".{binding}/mcp")),
        "https://evil.example/mcp".into(),
        "/server/child/mcp".into(),
    ] {
        let mut altered = row.clone();
        altered["managed_connection"]["endpoint"] = bad.into();
        assert!(
            validate_managed_descriptor(&origin, target, &json!({"servers":[altered]})).is_err()
        );
    }
    assert!(
        validate_managed_descriptor(&origin, "child", &json!({"servers":[row.clone()]})).is_err()
    );
    assert!(
        validate_managed_descriptor(
            &origin,
            target,
            &json!({"servers":[row.clone(),row.clone()]})
        )
        .is_err()
    );
    assert!(
        validate_managed_descriptor(
            &origin,
            target,
            &json!({"servers":[row.clone(), {"server_id":"mcp:shell:other:child"}]})
        )
        .is_err()
    );
    assert!(
        validate_managed_descriptor(
            &Url::parse("http://owner.example/mcp").unwrap(),
            target,
            &json!({"servers":[row.clone()]})
        )
        .is_err()
    );
    let mut bad = row;
    bad["meta"]["child_ref"] = "other".into();
    assert!(validate_managed_descriptor(&origin, target, &json!({"servers":[bad]})).is_err());
}

#[tokio::test]
async fn managed_discovery_requires_owner_authorization_before_network() {
    let relay = Relay::new(
        Url::parse("https://owner.example/mcp").unwrap(),
        HeaderMap::new(),
    )
    .unwrap();
    assert!(matches!(
        relay.managed_descriptor("mcp:shell:fixture:child").await,
        Err("gptadmin_unauthorized")
    ));
}

#[test]
fn search_context_is_forwarded_to_exec_fixture() {
    let search = json!({
        "instructions": {"context": "Use gptadmin.exec only through the approved MCP seam."}
    });
    let context = instruction_context(&search).unwrap().to_owned();
    let exec = exec_arguments(
        "return await mcp.call(\"shell\",\"exec\",{});".into(),
        context,
    );

    assert_eq!(
        exec["context"],
        "Use gptadmin.exec only through the approved MCP seam."
    );
    assert_eq!(
        exec["code"],
        "return await mcp.call(\"shell\",\"exec\",{});"
    );
}

#[test]
fn missing_search_context_is_rejected() {
    assert_eq!(
        instruction_context(&json!({})),
        Err("gptadmin_instruction_context_missing")
    );
}

#[test]
fn context_step_prefers_schema_context_and_falls_back_to_search() {
    let schema_with_context = json!({"context": "from-schema"});
    let schema_nested = json!({"instructions": {"context": "nested"}});
    for (case, schema, expected) in [
        (
            "schema reply carries context",
            Ok(schema_with_context),
            ContextStep::Use("from-schema".into()),
        ),
        (
            "schema nests context under instructions",
            Ok(schema_nested),
            ContextStep::Use("nested".into()),
        ),
        (
            "schema failed (hub rejects it)",
            Err("gptadmin_tool_failed"),
            ContextStep::TrySearch,
        ),
        (
            "schema has no context",
            Ok(json!({"tools": []})),
            ContextStep::TrySearch,
        ),
    ] {
        assert_eq!(context_step_after_schema(&schema), expected, "{case}");
    }
}

#[test]
fn search_fallback_context_and_errors_are_unchanged() {
    for (case, search, expected) in [
        (
            "search carries context",
            Ok(json!({"context": "legacy"})),
            Ok("legacy".to_owned()),
        ),
        (
            "search failed with the 1250 rejection code",
            Err("gptadmin_tool_failed"),
            Err("gptadmin_tool_failed"),
        ),
        (
            "search reply without context",
            Ok(json!({})),
            Err("gptadmin_instruction_context_missing"),
        ),
    ] {
        assert_eq!(context_from_search(&search), expected, "{case}");
    }
}

#[test]
fn both_probes_failing_reports_the_search_error_as_before() {
    let schema = Err("gptadmin_unsupported");
    let search = Err("gptadmin_tool_failed");
    let resolved = match context_step_after_schema(&schema) {
        ContextStep::Use(value) => Ok(value),
        ContextStep::TrySearch => context_from_search(&search),
    };
    assert_eq!(resolved, Err("gptadmin_tool_failed"));
}

/// Reads one HTTP/1.1 POST whose body is JSON-RPC and returns the parsed body.
async fn read_fixture_request(socket: &mut tokio::net::TcpStream) -> Value {
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    let mut buffer = [0; 4096];
    let head = loop {
        let size = socket.read(&mut buffer).await.unwrap();
        assert!(size > 0, "fixture request header ended early");
        bytes.extend_from_slice(&buffer[..size]);
        if let Some(at) = bytes.windows(4).position(|v| v == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let headers = String::from_utf8(bytes[..head].to_vec())
        .unwrap()
        .to_ascii_lowercase();
    let length: usize = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .unwrap()
        .parse()
        .unwrap();
    while bytes.len() < head + length {
        let size = socket.read(&mut buffer).await.unwrap();
        assert!(size > 0, "fixture request body ended early");
        bytes.extend_from_slice(&buffer[..size]);
    }
    serde_json::from_slice(&bytes[head..head + length]).unwrap()
}

/// Hub 1250 answers `search {}` with HTTP 200 and a failed structuredContent.
/// The relay must still obtain the instruction context (via `schema`) before exec.
#[tokio::test]
async fn relay_call_survives_hub_1250_rejecting_empty_search() {
    use tokio::io::AsyncWriteExt;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut server = tokio::spawn(async move {
        let mut calls = Vec::new();
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_fixture_request(&mut socket).await;
            let tool = request["params"]["name"].as_str().unwrap_or_default().to_owned();
            let arguments = request["params"]["arguments"].clone();
            let result = match tool.as_str() {
                "search" if arguments == json!({}) => json!({"structuredContent":{
                    "status":"failed","error":"query must contain 1..256 bytes"
                }}),
                "schema" if arguments == json!({"target":"hub"}) => {
                    json!({"structuredContent":{"context":"hub-context"}})
                }
                "exec" => json!({"structuredContent":{"ok":true}}),
                _ => json!({"structuredContent":{"status":"failed","error":"unexpected call"}}),
            };
            let body = json!({"jsonrpc":"2.0","id":request["id"],"result":result}).to_string();
            let wire = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(wire.as_bytes()).await.unwrap();
            calls.push(request);
            if tool == "exec" {
                break calls;
            }
        }
    });
    let mut headers = HeaderMap::new();
    headers.insert(
        reqwest::header::AUTHORIZATION,
        HeaderValue::from_static("Bearer fixture-owner"),
    );
    let relay = Relay::new(
        Url::parse(&format!("http://{address}/mcp")).unwrap(),
        headers,
    )
    .unwrap();
    *relay.initialized.lock().await = Some(None);
    let outcome = relay
        .call(
            "mcp:shell:fixture:child",
            "session_create",
            json!({"request_key":"fixture"}),
        )
        .await;
    assert_eq!(outcome, Ok(json!({"ok":true})));
    let calls = tokio::time::timeout(Duration::from_secs(5), &mut server)
        .await
        .expect("fixture server finished")
        .unwrap();
    let names: Vec<_> = calls
        .iter()
        .map(|row| row["params"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["schema", "exec"]);
    assert_eq!(calls[1]["params"]["arguments"]["context"], "hub-context");
}
