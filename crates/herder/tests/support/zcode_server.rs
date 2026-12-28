//! Fake native server: scenario replies and WebSocket transport.
use super::*;

struct Answer {
    reply: Result<Value, Value>,
    fires: Vec<Value>,
    drop: bool,
    /// Work that starts only once the answer is on the wire.
    after: Option<Box<dyn FnOnce() + Send>>,
}

fn ok(payload: Value) -> Answer {
    Answer {
        reply: Ok(payload),
        fires: Vec::new(),
        drop: false,
        after: None,
    }
}

fn fail(message: &str) -> Answer {
    Answer { reply: Err(json!({"message": message})), ..ok(Value::Null) }
}

/// The loaded session document, or the draft one (no messages, a deferred draft).
fn session_payload(session: &str, cwd: &str, draft: bool) -> Value {
    json!({
        "session": {"sessionId": session, "status": "idle", "traceId": "trace-1",
            "workspace": {"workspacePath": cwd, "workspaceIdentity": match cwd.trim_end_matches('/') { "" => "/", bare => bare }}},
        "messages": if draft { json!([]) } else { json!([{"id": "m1"}]) },
        "runtime": {"eventSeq": 0, "stateRevision": 1, "pendingRequestIds": [],
            "activeTurnId": null, "activeTurnKind": null},
        "settings": {"model": {"current": {"providerId": "p", "modelId": "m"}},
            "permission": {"mode": "build"}},
    })
}

/// One conversation snapshot frame, the wire shape `queue/frames.rs` accepts.
fn snapshot(session: &str, draft: bool, queued: bool) -> Value {
    let phase = if draft { "draft" } else { "error" };
    let items = if queued {
        json!([{"queueItemId": "queued-1"}])
    } else {
        json!([])
    };
    let topic = format!("conversation/{session}");
    json!({"topic": topic, "subscriptionId": SUB, "kind": "complete", "wireVersion": 3,
        "logicalFrameId": "frame-1", "logicalFrameOrdinal": 1,
        "frame": {"subscriptionId": SUB, "topic": topic, "fromSeq": 0, "toSeq": 7,
            "payload": {"kind": "snapshot", "snapshot": {"seq": 7, "logEpoch": EPOCH,
                "revision": 7, "sessionId": session,
                "control": {"phase": phase, "sessionEnded": false, "activeWorks": [],
                    "apiRetry": null, "stopState": "idle", "canStop": false},
                "queue": {"autoDrain": false, "items": items}}}}})
}

fn accepted_input(envelope: &Value, delivery: &Value) -> Answer {
    ok(json!({"commandId": envelope["commandId"], "status": "accepted",
        "result": {"type": "inputAccepted", "inputId": envelope["commandId"],
            "delivery": delivery}}))
}

fn answer(shared: &Shared, method: &str, args: &Value) -> Answer {
    let session = args["sessionId"].as_str().unwrap_or_default().to_owned();
    let cwd = args["workspacePath"].as_str().unwrap_or_default().to_owned();
    let root = registered_root(&project_tree(&shared.root), &cwd).unwrap_or_else(|| cwd.clone());
    let counters = &shared.counters;
    let mut state = shared.state.lock().unwrap();
    let created = counters
        .drafts.lock().unwrap().iter()
        .find(|(s, _)| s == &session)
        .map(|(_, a)| a.clone());
    // The native session keeps the directory it was created in, whatever the request names.
    let home = created.as_ref().map_or(&cwd, |_| &root).to_owned();
    let draft = state.1 || (created.is_some() && !counters.accepted.lock().unwrap().contains(&session));
    match method {
        "readTree" => ok(project_tree(&shared.root)),
        "loadMcpFromUserDirectory" => ok(json!({"servers": []})),
        "getView" => ok(json!({"providers": [{"providerId": "prov", "models": [{"modelId": "glm", "config": {"optionSpecs": {"reasoningLevel": {"values": ["low", "high"]}}}}]}]})),
        "renameTask" => {
            counters.renames.lock().unwrap().push(args.clone());
            ok(json!({}))
        }
        "readSession" => {
            let trace = created.as_ref().map(|a| a["sessionTraceId"].clone());
            let nth = counters.reads.fetch_add(1, Ordering::SeqCst) + 1;
            if shared.scenario.refuse_read_any_at == Some(nth) {
                return fail("fixture read refused");
            }
            // Counted from the draft's creation, so the handshake reads do not shift it.
            if draft {
                let nth = counters.draft_reads.fetch_add(1, Ordering::SeqCst) + 1;
                if shared.scenario.fail_read_at == Some(nth) {
                    return fail("fixture read refused");
                }
            }
            // Observed on 4.1.2: a live session is found by the workspace key it was created with.
            if !state.0 || created.as_ref().is_some_and(|a| a["workspaceKey"] != args["workspaceKey"]) {
                return fail(RUNTIME_NOT_READY);
            }
            let mut payload = session_payload(&session, &root, draft);
            if shared.scenario.running {
                payload["session"]["status"] = json!("running");
                payload["runtime"]["activeTurnId"] = json!("app-turn");
            }
            if shared.scenario.pending_approval {
                payload["runtime"]["pendingRequestIds"] = json!(["approval"]);
            }
            if let Some(trace) = trace {
                payload["session"]["traceId"] = if shared.scenario.changed_draft_trace && counters.sends.load(Ordering::SeqCst) != 0 {
                    json!("changed-trace")
                } else { trace };
            }
            if shared.scenario.failed_turns && !draft {
                payload["session"]["status"] = json!("error");
            }
            ok(payload)
        }
        "subscribeConversationV4" => {
            counters.subscribes.fetch_add(1, Ordering::SeqCst);
            // Subscribing is the lifecycle boundary that restores a cold session.
            state.0 = true;
            Answer {
                reply: Ok(json!({"ack": {"subscriptionId": SUB}})),
                fires: vec![snapshot(&session, draft, shared.scenario.queue_not_empty)],
                drop: false,
                after: None,
            }
        }
        "resyncConversationV4" => Answer {
            reply: Ok(json!({})),
            fires: vec![snapshot(&session, draft, shared.scenario.queue_not_empty)],
            drop: false,
            after: None,
        },
        "queryConversationCommandsV4" => {
            ok(json!({"results": [{"key": args["commands"][0], "result": "unknown"}]}))
        }
        "sendConversationCommandV4" => {
            let envelope = args["envelope"].clone();
            let nth = counters.sends.fetch_add(1, Ordering::SeqCst) + 1;
            counters.sent.lock().unwrap().push(envelope.clone());
            if shared.scenario.refuse_first_send && nth == 1 {
                let native = shared.root.parent().unwrap().join("cli/db/db.sqlite");
                if !shared.scenario.omit_refused_input {
                    store_refused_input(&native, &session, &home, &envelope);
                }
                let mut ack = json!({"commandId": envelope["commandId"], "status": "failed",
                    "reasonCode": "modelUnavailable", "message": "no such model", "revisionAtDecision": 21});
                if let Some(fields) = shared.scenario.refusal_ack {
                    let fields: serde_json::Value = serde_json::from_str(fields).unwrap();
                    ack.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
                }
                return ok(ack);
            }
            counters.accepted.lock().unwrap().push(session.clone());
            if let Some(delay) = shared.scenario.store_inputs_after {
                let native = shared.root.parent().unwrap().join("cli/db/db.sqlite");
                return Answer {
                    after: Some(Box::new(move || {
                        std::thread::sleep(delay);
                        store_input(&native, &session, &home, &envelope);
                    })),
                    ..accepted_input(&args["envelope"], &json!("startNow"))
                };
            }
            if shared.scenario.drop_on_send {
                return Answer {
                    reply: Ok(Value::Null),
                    fires: Vec::new(),
                    drop: true,
                    after: None,
                };
            }
            accepted_input(&envelope, &envelope["payload"]["requestedDelivery"])
        }
        "unsubscribeConversationV4" if shared.scenario.refuse_unsubscribe => fail("fixture unsubscribe refused"),
        "sendPrompt" => {
            counters.prompts.fetch_add(1, Ordering::SeqCst);
            *shared.last_input.lock().unwrap() =
                args["inputId"].as_str().unwrap_or_default().to_owned();
            ok(json!({"accepted": true, "sessionId": session, "turnId": "turn-1"}))
        }
        "readSessionEvents" => {
            let input = shared.last_input.lock().unwrap().clone();
            let turn = shared.scenario.turn_event.map(
                |kind| json!({"type": kind, "turnId": "turn-1", "payload": {"inputId": input}}),
            );
            ok(json!({"events": turn.into_iter().collect::<Vec<_>>()}))
        }
        "createSession" => {
            let nth = counters.creates.fetch_add(1, Ordering::SeqCst) + 1;
            if shared.scenario.drop_first_create && nth == 1 {
                return Answer {
                    reply: Ok(Value::Null),
                    fires: Vec::new(),
                    drop: true,
                    after: None,
                };
            }
            if shared.scenario.refuse_first_create && nth == 1 || shared.scenario.refuse_create_at == Some(nth) {
                return fail("fixture create refused");
            }
            // The real server refuses a create without its native project (202, nothing created).
            if args.get("projectId").is_none() {
                return fail("project.remote-project-required");
            }
            // It also compares the path with the registered root literally, slash included.
            if registered_root(&project_tree(&shared.root), &cwd).as_ref() != Some(&cwd) {
                return fail("project.cwd-not-in-roots");
            }
            let mut accepted = counters.created.lock().unwrap();
            let sid = match accepted.len() {
                0 => NEW_SESSION.to_owned(),
                n => format!("{NEW_SESSION}-{}", n + 1),
            };
            accepted.push(args.clone());
            drop(accepted);
            counters.drafts.lock().unwrap().push((sid.clone(), args.clone()));
            state.0 = true;
            let mut payload = session_payload(&sid, &cwd, true);
            payload["session"]["traceId"] = args["sessionTraceId"].clone();
            ok(payload)
        }
        // Observed on 4.1.2: a session that is not loaded has no message read.
        "readSessionMessages" if !state.0 => fail("Session is not active: fixture"),
        _ => ok(json!({})),
    }
}

pub(super) async fn serve_one(stream: tokio::net::TcpStream, shared: Arc<Shared>) {
    let mut head = vec![0; 4096];
    let headers = loop {
        let n = stream.peek(&mut head).await.unwrap_or(0);
        if let Some(end) = head[..n].windows(4).position(|w| w == b"\r\n\r\n") {
            break head[..end + 4].to_vec();
        }
        if n == 0 || n == head.len() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    };
    let text = String::from_utf8_lossy(&headers).to_ascii_lowercase();
    if !text.contains("upgrade: websocket") {
        let mut stream = stream;
        let mut sink = vec![0; headers.len()];
        stream.read_exact(&mut sink).await.unwrap();
        let body = r#"{"capability":"cap-fixture"}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(reply.as_bytes()).await.unwrap();
        return;
    }
    let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    if socket.send(frame(200, 0, &Value::Null)).await.is_err() {
        return;
    }
    let mut listener = 0;
    while let Some(Ok(Message::Binary(bytes))) = socket.next().await {
        let Some((header, payload)) = decode(&bytes) else {
            return;
        };
        match header.first().and_then(Value::as_u64) {
            Some(102) => listener = header[1].as_u64().unwrap_or_default(),
            Some(100) => {
                let id = header[1].as_u64().unwrap_or_default();
                let method = header[3].as_str().unwrap_or_default().to_owned();
                let reply = answer(&shared, &method, &payload[0]);
                if reply.drop {
                    return;
                }
                let sent = match reply.reply {
                    Ok(value) => socket.send(frame(201, id, &value)).await,
                    Err(value) => socket.send(frame(202, id, &value)).await,
                };
                if sent.is_err() {
                    return;
                }
                if let Some(work) = reply.after {
                    std::thread::spawn(work);
                }
                for fire in reply.fires {
                    if socket.send(frame(204, listener, &fire)).await.is_err() {
                        return;
                    }
                }
            }
            _ => {}
        }
    }
}
