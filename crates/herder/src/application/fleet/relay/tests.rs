use super::*;
use crate::workflows::WorkflowResourceTransport;
use std::io::{Read, Write};

#[test]
fn only_a_matching_exec_error_envelope_proves_rejection() {
    let exec = json!({
        "jsonrpc": "2.0", "id": 41, "method": "tools/call",
        "params": {"name": "exec", "arguments": {"code": "fixture"}}
    });
    let rejected = json!({
        "jsonrpc": "2.0", "id": 41,
        "error": {"code": -32601, "message": "unknown tool exec"}
    });
    let mut job = exec.clone();
    job["params"]["name"] = json!("job");
    let mut initialize = exec.clone();
    initialize["method"] = json!("initialize");
    let mut notification = exec.clone();
    notification.as_object_mut().unwrap().remove("id");
    for (case, request, response, expected) in [
        ("exact exec rejection", exec.clone(), rejected.clone(), true),
        (
            "job rejection is after possible dispatch",
            job,
            rejected.clone(),
            false,
        ),
        (
            "initialization is a different request",
            initialize,
            rejected.clone(),
            false,
        ),
        (
            "a notification has no response identity",
            notification,
            rejected.clone(),
            false,
        ),
        (
            "foreign response id",
            exec.clone(),
            json!({"jsonrpc":"2.0","id":42,"error":{"code":-32601,"message":"unknown tool exec"}}),
            false,
        ),
        (
            "string response id",
            exec.clone(),
            json!({"jsonrpc":"2.0","id":"41","error":{"code":-32601,"message":"unknown tool exec"}}),
            false,
        ),
        (
            "missing protocol",
            exec.clone(),
            json!({"id":41,"error":{"code":-32601,"message":"unknown tool exec"}}),
            false,
        ),
        (
            "different RPC error",
            exec.clone(),
            json!({"jsonrpc":"2.0","id":41,"error":{"code":-32602,"message":"unknown tool exec"}}),
            false,
        ),
        (
            "string error code",
            exec.clone(),
            json!({"jsonrpc":"2.0","id":41,"error":{"code":"-32601","message":"unknown tool exec"}}),
            false,
        ),
        (
            "incomplete error object",
            exec.clone(),
            json!({"jsonrpc":"2.0","id":41,"error":{"code":-32601}}),
            false,
        ),
        (
            "result and error cannot prove rejection",
            exec.clone(),
            json!({"jsonrpc":"2.0","id":41,"result":null,"error":{"code":-32601,"message":"unknown tool exec"}}),
            false,
        ),
        (
            "nested result error may follow execution",
            exec.clone(),
            json!({"jsonrpc":"2.0","id":41,"result":{"error":{"code":-32601,"message":"unknown child tool"}}}),
            false,
        ),
        (
            "textual legacy code is not admission proof",
            exec,
            json!({"jsonrpc":"2.0","id":41,"result":{"structuredContent":{"code":"legacy_tool_required","message":"unknown tool"}}}),
            false,
        ),
    ] {
        assert_eq!(
            confirms_exec_rejection(&request, &response),
            expected,
            "{case}"
        );
    }
}

#[test]
fn relay_failure_requires_exec_rejection_proof_to_clear_submission() {
    use RelayCallFailure::*;
    let legacy = super::super::LEGACY_TOOL_REQUIRED;
    for (submitted, exec_rejected, code, expected) in [
        (
            false,
            false,
            "gptadmin_context_missing",
            BeforeAdmission("gptadmin_context_missing"),
        ),
        (
            true,
            false,
            "gptadmin_unavailable",
            OutcomeUnknown("gptadmin_unavailable"),
        ),
        (
            true,
            false,
            "gptadmin_deadline",
            OutcomeUnknown("gptadmin_deadline"),
        ),
        (true, false, legacy, OutcomeUnknown(legacy)),
        (
            true,
            false,
            "gptadmin_job_identity_missing",
            OutcomeUnknown("gptadmin_job_identity_missing"),
        ),
        (false, true, legacy, BeforeAdmission(legacy)),
        (true, true, legacy, BeforeAdmission(legacy)),
    ] {
        let actual = relay_call_failure(submitted, exec_rejected, code);
        assert_eq!(actual, expected);
        assert_eq!(actual.code(), code);
    }
}

#[tokio::test]
async fn relay_exec_rejection_is_distinct_from_job_nested_error_and_lost_response() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[derive(Clone, Copy, Debug)]
    enum Reply {
        Lost,
        Nested,
        Job,
        /// A call the hub returns as it stands: the id stands only in the code it proposes (recorded 30.12).
        ProposedWait,
        ForeignId,
        Rejected,
    }

    let fixture = tempfile::TempDir::new().unwrap();
    let legacy = super::super::LEGACY_TOOL_REQUIRED;
    for (index, reply) in [
        Reply::Lost,
        Reply::Nested,
        Reply::Job,
        Reply::ProposedWait,
        Reply::ForeignId,
        Reply::Rejected,
    ]
    .into_iter()
    .enumerate()
    {
        let listener = {
            let std = crate::test_ports::loopback_listener();
            std.set_nonblocking(true).unwrap();
            tokio::net::TcpListener::from_std(std).unwrap()
        };
        let address = listener.local_addr().unwrap();
        let mut server = tokio::spawn(async move {
            let mut requests = Vec::new();
            let count = if matches!(reply, Reply::Job | Reply::ProposedWait) { 2 } else { 1 };
            for step in 0..count {
                let (mut socket, _) = listener.accept().await.unwrap();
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
                let request: Value = serde_json::from_slice(&bytes[head..head + length]).unwrap();
                assert_eq!(request["method"], "tools/call");
                let name = if step == 0 { "exec" } else { "job" };
                assert_eq!(request["params"]["name"], name);
                let id = request["id"].clone();
                requests.push(request);
                if matches!(reply, Reply::Lost) {
                    // The request was fully read, then its response is lost.
                    continue;
                }
                let response = match (reply, step) {
                    (Reply::Job, 0) => json!({"jsonrpc":"2.0","id":id,"result":{
                        "structuredContent":{"status":"queued","job_id":"owned-job","owner_target":"shell:receipt-owner"}
                    }}),
                    (Reply::ProposedWait, 0) => json!({"jsonrpc":"2.0","id":id,"result":{
                        "structuredContent":{"calls":1,"status":"completed","result":{"status":"running","next_call":{
                            "name":"ro",
                            "arguments":{"code":"return await mcp.tasks.wait({\"owner_endpoint\":\"https://owner.example:19443\",\"owner_target\":\"shell:receipt-owner\",\"taskId\":\"ot1.owned.t1\"})"}
                        }}}
                    }}),
                    (Reply::Nested, _) => json!({"jsonrpc":"2.0","id":id,"result":{
                        "error":{"code":-32601,"message":"unknown child tool"}
                    }}),
                    (Reply::ForeignId, _) => json!({"jsonrpc":"2.0","id":99999,
                        "error":{"code":-32601,"message":"unknown tool exec"}}),
                    _ => json!({"jsonrpc":"2.0","id":id,
                        "error":{"code":-32601,"message":"unknown tool"}}),
                };
                let body = response.to_string();
                let wire = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(wire.as_bytes()).await.unwrap();
            }
            requests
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
        // These are cached results of an earlier successful initialization/search.
        *relay.initialized.lock().await = Some(None);
        *relay.instruction_context.lock().await = Some("fixture-context".into());
        let outcome = relay
            .call_with_admission(
                "mcp:shell:fixture:child",
                "effect",
                json!({"fixture":index}),
            )
            .await;
        let observed = tokio::time::timeout(Duration::from_secs(5), &mut server).await;
        if observed.is_err() {
            server.abort();
            let _ = server.await;
            panic!("fixture server did not finish its expected requests");
        }
        let requests = observed.unwrap().unwrap();
        std::fs::write(
            fixture.path().join(format!("requests-{index}.json")),
            serde_json::to_vec(&requests).unwrap(),
        )
        .unwrap();
        assert_eq!(
            requests
                .iter()
                .filter(|row| row["params"]["name"] == "exec")
                .count(),
            1
        );
        assert_eq!(
            requests[0]["params"]["arguments"]["context"],
            "fixture-context"
        );
        if matches!(reply, Reply::Job) {
            assert_eq!(
                requests[1]["params"]["arguments"],
                json!({
                    "id":"owned-job","detail":"full","owner_target":"shell:receipt-owner"
                })
            );
        }
        if matches!(reply, Reply::ProposedWait) {
            assert_eq!(requests[1]["params"]["arguments"], json!({"id":"ot1.owned.t1","detail":"full","owner_target":"shell:receipt-owner"}));
        }
        let expected = match reply {
            Reply::Rejected => RelayCallFailure::BeforeAdmission(legacy),
            Reply::Lost => RelayCallFailure::OutcomeUnknown("gptadmin_unavailable"),
            _ => RelayCallFailure::OutcomeUnknown(legacy),
        };
        assert_eq!(outcome.unwrap_err(), expected, "{reply:?}");
    }
}

#[test]
fn relay_failure_classification_keeps_post_submission_uncertainty() {
    use RelayCallFailure::*;
    for (submitted, code, expected) in [
        (
            false,
            "gptadmin_deadline",
            BeforeAdmission("gptadmin_deadline"),
        ),
        (
            false,
            "gptadmin_context_missing",
            BeforeAdmission("gptadmin_context_missing"),
        ),
        (
            true,
            "gptadmin_deadline",
            OutcomeUnknown("gptadmin_deadline"),
        ),
        (
            true,
            "gptadmin_rpc_failed",
            OutcomeUnknown("gptadmin_rpc_failed"),
        ),
        (
            true,
            "gptadmin_job_identity_missing",
            OutcomeUnknown("gptadmin_job_identity_missing"),
        ),
    ] {
        let failure = relay_call_failure(submitted, false, code);
        assert_eq!(failure, expected);
        assert_eq!(failure.code(), code);
    }
}

#[tokio::test]
async fn workflow_adapter_and_resource_methods_reject_missing_owner_auth() {
    let relay = Relay::new(
        Url::parse("https://owner.example/mcp").unwrap(),
        HeaderMap::new(),
    )
    .unwrap();
    assert!(
        relay
            .subscribe("mcp:shell:fixture:child", "fixture://inbox")
            .await
            .is_err()
    );
    assert!(
        relay
            .resources_list("mcp:shell:fixture:child", None)
            .await
            .is_err()
    );
    assert!(
        relay
            .resources_templates_list("mcp:shell:fixture:child", None)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn workflow_adapter_exercises_real_http_discovery_list_read_and_wake() {
    let listener = crate::test_ports::loopback_listener();
    let address = listener.local_addr().unwrap();
    let target = "mcp:shell:fixture:child";
    let path = "/connection/bound.bWNwOnNoZWxsOmZpeHR1cmU6Y2hpbGQ/mcp";
    let binding = "a".repeat(64);
    let server = std::thread::spawn(move || {
        let rotated = "b".repeat(64);
        for step in 0..11 {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = Vec::new();
            let mut buf = [0; 4096];
            let head = loop {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
                if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                    break i + 4;
                }
            };
            let raw = String::from_utf8(bytes[..head].to_vec()).unwrap();
            let headers = raw.to_ascii_lowercase();
            assert!(headers.contains("authorization: bearer fixture-owner\r\n"));
            let len: usize = headers
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .unwrap()
                .parse()
                .unwrap();
            while bytes.len() < head + len {
                let n = socket.read(&mut buf).unwrap();
                assert!(n > 0);
                bytes.extend_from_slice(&buf[..n]);
            }
            let request: Value = serde_json::from_slice(&bytes[head..head + len]).unwrap();
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            let method = request["method"].as_str().unwrap();
            let body = if step == 1 {
                String::new()
            } else if step == 0 {
                json!({"jsonrpc":"2.0","id":id,"result":{}}).to_string()
            } else if [2, 5, 9].contains(&step) {
                assert_eq!(request["params"]["name"], "discover");
                assert_eq!(
                    request["params"]["arguments"],
                    json!({"query":target,"detail":"full"})
                );
                let generation = if step == 2 { &binding } else { &rotated };
                json!({"jsonrpc":"2.0","id":id,"result":{"structuredContent":{"servers":[{"server_id":target,"meta":{"parent_server_id":"shell:fixture","child_ref":"child"},"managed_connection":{"target":target,"endpoint":path,"binding_generation":generation}}]}}}).to_string()
            } else {
                assert!(raw.starts_with(&format!("POST {path} HTTP/1.1\r\n")));
                assert!(!raw.lines().next().unwrap().contains(&binding));
                let generation = if [6, 10].contains(&step) {
                    &rotated
                } else {
                    &binding
                };
                assert!(
                    headers.contains(&format!("gptadmin-connection-binding: {generation}\r\n"))
                );
                assert!(headers.contains(&format!("mcp-method: {method}\r\n")));
                assert!(headers.contains("mcp-protocol-version: 2026-07-28\r\n"));
                assert_eq!(
                    request["params"]["_meta"]["io.modelcontextprotocol/clientInfo"]["version"],
                    env!("CARGO_PKG_VERSION")
                );
                if step == 4 {
                    assert_eq!(method, "subscriptions/listen");
                    format!(
                        "data: {}\n\ndata: {}\n\n",
                        json!({"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":{"notifications":{"resourceSubscriptions":["fixture://inbox"]},"_meta":{"io.modelcontextprotocol/subscriptionId":id}}}),
                        json!({"jsonrpc":"2.0","method":"notifications/resources/updated","params":{"uri":"fixture://inbox","_meta":{"io.modelcontextprotocol/subscriptionId":id}}})
                    )
                } else {
                    let result = match step {
                        3 => {
                            assert_eq!(method, "server/discover");
                            json!({"capabilities":{"resources":{}}})
                        }
                        7 | 8 => {
                            assert_eq!(method, "resources/read");
                            assert!(headers.contains("mcp-name: fixture://inbox\r\n"));
                            let uri = if step == 7 {
                                "fixture://unrelated"
                            } else {
                                "fixture://inbox"
                            };
                            json!({"contents":[{"uri":uri,"text":"fixture"}]})
                        }
                        6 => {
                            assert_eq!(method, "resources/list");
                            json!({"resources":[{"uri":"fixture://inbox"}]})
                        }
                        10 => {
                            assert_eq!(method, "resources/templates/list");
                            assert_eq!(request["params"]["cursor"], "next");
                            json!({"resourceTemplates":[]})
                        }
                        _ => unreachable!(),
                    };
                    json!({"jsonrpc":"2.0","id":id,"result":result}).to_string()
                }
            };
            if step == 8 {
                let frames = format!(
                    "data: {{\"jsonrpc\":\"2.0\",\"method\":\"notifications/message\"}}\n\ndata: {body}\n\n"
                );
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
                for chunk in frames.as_bytes().chunks(13) {
                    write!(socket, "{:x}\r\n", chunk.len()).unwrap();
                    socket.write_all(chunk).unwrap();
                    socket.write_all(b"\r\n").unwrap();
                }
                // Deliberately leave the stream open until the client drops it.
                assert_eq!(socket.read(&mut buf).unwrap(), 0);
                continue;
            }
            let content_type = if step == 4 {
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
    let mut subscription = relay.subscribe(target, "fixture://inbox").await.unwrap();
    assert_eq!(subscription.accepted_uris, ["fixture://inbox"]);
    assert_eq!(subscription.notifications.recv().await, Some(()));
    assert_eq!(
        relay.resources_list(target, None).await.unwrap()["resources"][0]["uri"],
        "fixture://inbox"
    );
    assert_eq!(
        (subscription.read)().await.unwrap_err(),
        "gptadmin_invalid_response"
    );
    let result = tokio::time::timeout(Duration::from_secs(2), (subscription.read)())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(result["contents"][0]["text"], "fixture");
    assert_eq!(
        relay
            .resources_templates_list(target, Some("next"))
            .await
            .unwrap()["resourceTemplates"],
        json!([])
    );
    server.join().unwrap();
}

#[test]
fn unsettled_create_replies_keep_their_structured_code_through_unwrap() {
    let text = |body: Value| json!({"isError": true, "content": [{"type": "text", "text": body.to_string()}]});
    // The exact shape a child create returns while it is still starting: repeat with the same key.
    let pending = text(json!({
        "code": "create_pending", "effect": "unknown", "retry": "safe_same_key",
        "message": "the session_create is admitted and still starting",
        "task_ref": "create-operation:fixture",
    }));
    assert_eq!(unwrap(pending), Err("gptadmin_create_pending"));
    // The first timed-out create, once it settles: the outcome is unknown and must not be repeated.
    let unknown = json!({
        "isError": true,
        "structuredContent": {
            "create": {"effect": "unknown"},
            "diagnostic": {"code": "outcome_unknown", "effect": "unknown", "retry": "forbidden"},
            "manual_confirmation": {"required": true},
        },
    });
    assert_eq!(unwrap(unknown), Err("gptadmin_outcome_unknown"));
    let refused = text(json!({"code": "adapter_refused", "effect": "none", "retry": "forbidden"}));
    assert_eq!(unwrap(refused), Err("gptadmin_tool_failed"));
    assert_eq!(unwrap(json!({"isError": true})), Err("gptadmin_tool_failed"));
}

#[test]
fn confirmed_create_with_unknown_first_prompt_is_outcome_unknown() {
    // The hub nests the first prompt's unknown outcome under `prompt`, beside a confirmed create.
    // The session exists, but the prompt may or may not have been delivered: never repeat it.
    let nested_with_code = json!({
        "isError": true,
        "structuredContent": {
            "create": {"effect": "confirmed", "session_ref": "session:x"},
            "prompt": {"effect": "unknown", "code": "outcome_unknown", "retry": "forbidden"},
        },
    });
    assert_eq!(unwrap(nested_with_code), Err("gptadmin_outcome_unknown"));
    let nested_without_code = json!({
        "isError": true,
        "structuredContent": {
            "create": {"effect": "confirmed", "session_ref": "session:x"},
            "prompt": {"effect": "unknown", "retry": "forbidden"},
        },
    });
    assert_eq!(unwrap(nested_without_code), Err("gptadmin_outcome_unknown"));
    // A prompt that is definitely not sent is a plain failure, not an unknown outcome.
    let nested_not_sent = json!({
        "isError": true,
        "structuredContent": {
            "create": {"effect": "confirmed", "session_ref": "session:x"},
            "prompt": {"effect": "none", "retry": "safe_same_key"},
        },
    });
    assert_eq!(unwrap(nested_not_sent), Err("gptadmin_tool_failed"));
}
