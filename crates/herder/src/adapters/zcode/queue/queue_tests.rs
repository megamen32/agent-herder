use super::super::{InstanceRef, ZcodeConnectionState};
use super::*;
use crate::domain::address::NodeRef;
use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, accept_async, connect_async};

fn logical(revision: u64, drained: bool) -> Value {
    json!({"subscriptionId":"sub","topic":"conversation/session","fromSeq":0,"toSeq":revision,
    "payload":{"kind":"snapshot","snapshot":{"seq":revision,"logEpoch":"epoch","revision":revision,
    "sessionId":"session","control":{"phase":"completedSuccess"},"queue":{"autoDrain":drained,
    "items":if drained {json!([])}else{json!([{"queueItemId":"one"}])}}}}})
}

#[test]
fn fragments_require_exact_owner_length_and_crc() {
    let bytes = serde_json::to_vec(&logical(7, false)).unwrap();
    assert_eq!(crc32(b"123456789"), 0xcbf43926);
    let (left, right) = bytes.split_at(bytes.len() / 2);
    let fragment = |index, part: &[u8]| {
        json!({"kind":"fragment","wireVersion":3,"logicalFrameOrdinal":1,
        "logicalFrameId":"frame","subscriptionId":"sub","topic":"conversation/session","fragmentIndex":index,
        "fragmentCount":2,"logicalBytes":bytes.len(),"checksum":{"algorithm":"crc32","value":format!("{:08x}",crc32(&bytes))},
        "dataBase64":STANDARD.encode(part)})
    };
    let mut frames = Frames::default();
    let last = fragment(1, right);
    assert!(
        frames
            .accept(last.clone(), "foreign", "session")
            .unwrap()
            .is_none()
    );
    for _ in 0..2 {
        assert!(
            frames
                .accept(last.clone(), "sub", "session")
                .unwrap()
                .is_none()
        );
    }
    let snapshot = frames
        .accept(fragment(0, left), "sub", "session")
        .unwrap()
        .unwrap();
    assert_eq!(
        snapshot.state().oldest_queue_item_id.as_deref(),
        Some("one")
    );
    for mut f in [fragment(1, right), fragment(0, left)] {
        f["checksum"]["value"] = json!("00000000");
        let complete = f["fragmentIndex"] == 0;
        assert_eq!(frames.accept(f, "sub", "session").is_err(), complete);
    }
}

async fn reply(socket: &mut WebSocketStream<TcpStream>, kind: u64, id: u64, payload: Value) {
    let mut body = encode_value(&json!([kind, id])).unwrap();
    body.extend(encode_value(&payload).unwrap());
    let mut bytes = vec![0; 13];
    bytes[0] = 1;
    bytes[9..13].copy_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend(body);
    socket.send(Message::Binary(bytes.into())).await.unwrap();
}

#[tokio::test]
async fn queue_wire_cas_and_receipt_after_consumption() {
    let server = crate::test_ports::loopback_listener_async();
    let addr = server.local_addr().unwrap();
    let fixture = tokio::spawn(async move {
        let mut socket = accept_async(server.accept().await.unwrap().0)
            .await
            .unwrap();
        let mut listener = 0;
        let mut sent = false;
        let mut read_count = 0;
        let mut resync_count = 0;
        let mut methods = vec![];
        let mut disposed = false;
        while let Some(Ok(Message::Binary(bytes))) = socket.next().await {
            let (h, p) = decode_frame(&bytes).unwrap();
            let id = h[1].as_u64().unwrap();
            if h[0] == 102 {
                assert_eq!(h[3], "onDynamicConversationFrame");
                assert_eq!(p["workspaceKey"], "/fixture");
                listener = id;
                continue;
            }
            if h[0] == 103 {
                assert_eq!(id, listener);
                disposed = true;
                continue;
            }
            let method = h[3].as_str().unwrap();
            methods.push(method.to_owned());
            let args = &p[0];
            assert_eq!(args["sessionId"], "session");
            assert_eq!(args["runtimePolicy"], "existing-only");
            let ack = json!({"commandId":"input","status":"accepted","revisionAtDecision":8});
            let result = match method {
                "readSession" => {
                    read_count += 1;
                    json!({"session":{"sessionId":"session","status":"idle"},"runtime":{"pendingRequestIds":if matches!(read_count,2|4) {json!(["blocked"])}else{json!([])}}})
                }
                "subscribeConversationV4" | "resyncConversationV4" => {
                    if sent {
                        assert_eq!(args["base"], Value::Null);
                        assert_eq!(args["forceSnapshot"], true);
                        resync_count += 1;
                    }
                    let frame = logical(if sent { 8 } else { 7 }, sent && resync_count <= 2);
                    let mut wire = json!({"topic":frame["topic"],"subscriptionId":"sub","kind":"complete","wireVersion":3,"logicalFrameId":"f","logicalFrameOrdinal":1,"frame":frame});
                    wire["subscriptionId"] = json!("foreign");
                    reply(&mut socket, 204, listener, wire.clone()).await;
                    wire["subscriptionId"] = json!("sub");
                    reply(&mut socket, 204, listener, wire).await;
                    if sent {
                        json!({})
                    } else {
                        json!({"ack":{"subscriptionId":"sub"}})
                    }
                }
                "queryConversationCommandsV4" => {
                    if args["commands"][0]["commandId"] == "preflight-error" {
                        reply(
                            &mut socket,
                            202,
                            id,
                            json!({"message":"receipt store unavailable"}),
                        )
                        .await;
                        continue;
                    }
                    assert_eq!(
                        args["commands"],
                        json!([{"commandId":"input","sessionId":"session"}])
                    );
                    json!({"results":[{"key":args["commands"][0],"result":if sent {ack} else {json!("unknown")}}]})
                }
                "sendConversationCommandV4" => {
                    assert!(!sent);
                    let mut envelope = args["envelope"].clone();
                    assert!(
                        envelope
                            .as_object_mut()
                            .unwrap()
                            .remove("issuedAt")
                            .unwrap()
                            .is_u64()
                    );
                    assert_eq!(
                        envelope,
                        json!({"commandId":"input","clientId":"agent-herder","sessionId":"session","type":"setAutoDrain","baseLogEpoch":"epoch","baseRevision":7,"payload":{"autoDrain":true}})
                    );
                    sent = true;
                    // Command persisted, but the RPC returned an error instead of its receipt.
                    reply(&mut socket, 202, id, json!({"message":"reply unavailable"})).await;
                    continue;
                }
                "unsubscribeConversationV4" => {
                    assert!(disposed);
                    assert_eq!(args["subscriptionId"], "sub");
                    json!({})
                }
                _ => panic!("{method}"),
            };
            reply(&mut socket, 201, id, result).await;
        }
        methods
    });
    let socket: WebSocketStream<MaybeTlsStream<TcpStream>> =
        connect_async(format!("ws://{addr}")).await.unwrap().0;
    let conn = ZcodeConnection {
        instance: ZcodeInstance::new(
            InstanceRef {
                node: NodeRef("fixture".into()),
                instance_id: "fixture".into(),
            },
            "/fixture".into(),
        )
        .unwrap(),
        socket: Some(socket),
        state: ZcodeConnectionState::Connected,
        next_request_id: 1,
        buffered: Default::default(),
    };
    let transport = Subscription::attach(conn, json!({"workspaceKey":"/fixture"}), "session")
        .await
        .map_err(|(_, error)| error)
        .unwrap();
    let mut sub = QueueSubscription::subscribe(transport).await.unwrap();
    assert_eq!(sub.state().base_revision, 7);
    assert_eq!(sub.log_epoch(), "epoch");
    assert!(!sub.can_resume().await.unwrap());
    assert!(sub.can_resume().await.unwrap());
    assert!(matches!(
        sub.resume("preflight-error", 7, true, false, |_| panic!(
            "failed query reached dispatch"
        ))
        .await,
        Err(Error::RemoteRpcError(_))
    ));
    for (allow, recovering, rev, status) in [
        (false, false, 7, "not-submitted"),
        (true, false, 6, "stale-no-write"),
        (true, false, 7, "not-submitted"),
        (true, false, 7, "epoch mismatch"),
        (true, false, 7, "accepted"),
        (true, false, 7, "not-submitted"),
        (false, true, 7, "accepted"),
    ] {
        let mut marker_calls = 0;
        let result = sub
            .resume("input", rev, allow, recovering, |epoch| {
                assert_eq!(epoch, "epoch");
                marker_calls += 1;
                if status == "epoch mismatch" {
                    // Parent found a different epoch in the durable record at revision 7.
                    return Err(Error::ProtocolError);
                }
                Ok(())
            })
            .await;
        if status == "epoch mismatch" {
            assert_eq!(marker_calls, 1);
            assert!(matches!(result, Err(Error::ProtocolError)));
            continue;
        }
        assert_eq!(
            marker_calls,
            usize::from(status == "accepted" && !recovering)
        );
        let outcome = result.unwrap();
        assert_eq!(serde_json::to_value(outcome.status).unwrap(), status);
        if status == "accepted" {
            assert!(!sub.can_resume().await.unwrap());
            assert!(outcome.state.auto_drain);
            assert_eq!(outcome.state.pending_count, 0);
        }
    }
    assert!(matches!(
        sub.resume("input", 7, false, true, |_| panic!(
            "replay reached dispatch"
        ))
        .await,
        Err(Error::OutcomeUnknown)
    ));
    sub.close().await;
    assert_eq!(
        fixture.await.unwrap(),
        [
            "readSession",
            "subscribeConversationV4",
            "readSession",
            "readSession",
            "queryConversationCommandsV4",
            "queryConversationCommandsV4",
            "queryConversationCommandsV4",
            "queryConversationCommandsV4",
            "readSession",
            "queryConversationCommandsV4",
            "readSession",
            "queryConversationCommandsV4",
            "readSession",
            "sendConversationCommandV4",
            "queryConversationCommandsV4",
            "resyncConversationV4",
            "queryConversationCommandsV4",
            "queryConversationCommandsV4",
            "resyncConversationV4",
            "queryConversationCommandsV4",
            "resyncConversationV4",
            "unsubscribeConversationV4"
        ]
    );
}

#[test]
fn fresh_permission_and_turn_proof_is_required() {
    for runtime in [
        json!({}),
        json!({"pendingRequestIds":["p"]}),
        json!({"pendingRequestIds":[],"activeTurnId":"t"}),
        json!({"pendingRequestIds":[],"activeTurnKind":"user"}),
    ] {
        assert!(!can_send(
            &json!({"session":{"sessionId":"session","status":"idle"},"runtime":runtime}),
        ));
    }
}
