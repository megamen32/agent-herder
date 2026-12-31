//! Control dispatch and delivery receipts for fleet sessions.

use super::*;
use crate::history;

pub(super) async fn control(
    fleet: Arc<Fleet>,
    q: Params,
    input: Value,
    write: bool,
) -> Result<Json<Value>, ApiError> {
    let op = field(&input, "operation")?;
    if write != matches!(op, "message" | "stop" | "resume" | "set-target") {
        return Err(invalid("fleet_invalid_control"));
    }
    let (peer, reference, mut session) = fleet.session(&q).await?;
    session["link"] = json!(herder::session_link::inventory_link(&session));
    let key = input["inputId"].as_str().filter(|k| !k.is_empty());
    match op {
        "transcript" => {
            let limit = history::parse_limit(q.get("limit").map(String::as_str)).map_err(invalid)?;
            let offset = history::parse_cursor(input["cursor"].as_str()).map_err(invalid)?;
            let value = peer.read("session_messages", json!({"session_ref":reference})).await.map_err(invalid)?;
            let messages = value
                .pointer("/page/messages")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("fleet_invalid_history"))?;
            let complete = value["page"]["complete"] == true;
            Ok(Json(history::transcript_body(&session, messages, complete, limit, offset, true)))
        }
        "details" => {
            let mut args = json!({"session_ref":reference});
            if let Some(cursor) = input.get("cursor") {
                args["cursor"] = cursor.clone();
            }
            let value = peer.read("session_messages", args).await.map_err(invalid)?;
            let messages = value
                .pointer("/page/messages")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid("fleet_invalid_history"))?;
            let limit = input
                .get("limit")
                .map(|v| {
                    v.as_u64()
                        .filter(|n| (1..=100).contains(n))
                        .ok_or_else(|| invalid("inventory_page_limit"))
                })
                .transpose()?
                .unwrap_or(100) as usize;
            let start = messages.len().saturating_sub(limit);
            let shown: Vec<_> = messages[start..].iter().map(history::displayed).collect();
            Ok(Json(
                json!({"session":session,"messages":shown,"history":{"complete":start==0 && value["page"]["complete"]==true,"nextCursor":value["page"]["next_cursor"]}}),
            ))
        }
        "message-status" => {
            let key = key.ok_or_else(|| invalid("fleet_input_id_required"))?;
            let result = peer
                .read(
                    "deliver_receipt",
                    json!({"session_ref":reference,"request_key":key}),
                )
                .await
                .map_err(invalid)?;
            Ok(Json(receipt(key, &result)))
        }
        "message" => {
            let key = key.ok_or_else(|| invalid("fleet_input_id_required"))?;
            let mode = match input["mode"].as_str() {
                None | Some("queue") => "queue",
                Some("steer") => "current",
                _ => return Err(invalid("fleet_invalid_mode")),
            };
            let message = field(&input, "message")?;
            let args = json!({"mode":mode,"message":message,"sender":fleet.sender,"session_ref":reference,"request_key":key});
            match peer.call("deliver_message", args).await {
                Ok(result) => Ok(Json(receipt(key, &result))),
                Err(
                    "fleet_owner_unavailable"
                    | "fleet_invalid_response"
                    | "fleet_rpc_identity_mismatch"
                    | "gptadmin_unavailable"
                    | "gptadmin_deadline"
                    | "gptadmin_missing_response"
                    | "gptadmin_invalid_response"
                    | "gptadmin_rpc_failed"
                    | "gptadmin_response_limit"
                    | "gptadmin_job_identity_missing"
                    | "fleet_read_deadline"
                    | "meshd_send_failed"
                    | "meshd_invalid_response",
                ) => {
                    let result = peer
                        .read(
                            "deliver_receipt",
                            json!({"session_ref":reference,"request_key":key}),
                        )
                        .await;
                    match result {
                        Ok(v) if v["found"] == true => {
                            use herder::domain::{
                                adapter::{DispatchPlan, SendMode},
                                address::{InstanceRef, NodeRef, SessionAddress},
                            };
                            let address = SessionAddress {
                                instance: InstanceRef {
                                    node: NodeRef(peer.host.clone()),
                                    instance_id: peer.instance.clone(),
                                },
                                native_session_id: field(&session, "id")?.to_owned(),
                            };
                            let expected = herder::application::reconcile::dispatch_payload_binding(
                                &DispatchPlan {
                                    target: address,
                                    mode: if mode == "queue" {
                                        SendMode::Queue
                                    } else {
                                        SendMode::Current
                                    },
                                    expected_turn: None,
                                },
                                message,
                            );
                            if v["request_key"] != key
                                || v["session_ref"] != reference
                                || v["payload_hash"] != expected
                            {
                                return Err((
                                    StatusCode::CONFLICT,
                                    Json(json!({"inputId":key,"error":"request_key_conflict"})),
                                ));
                            }
                            Ok(Json(receipt(key, &v)))
                        }
                        Ok(_) => Err((
                            StatusCode::BAD_GATEWAY,
                            Json(json!({"inputId":key,"admissionUnknown":true})),
                        )),
                        Err(_) => Err((
                            StatusCode::BAD_GATEWAY,
                            Json(json!({"inputId":key,"admissionUnknown":true})),
                        )),
                    }
                }
                Err(code) => Err((
                    StatusCode::CONFLICT,
                    Json(json!({"inputId":key,"error":code})),
                )),
            }
        }
        "set-target" => {
            let current = peer
                .read("session_context", json!({"session_ref":reference}))
                .await
                .map_err(invalid)?;
            let workspace = &current["workspace"];
            let host = input["hostId"]
                .as_str()
                .or(workspace["node_ref"].as_str())
                .unwrap_or(peer.host.as_str());
            let cwd = input["cwd"]
                .as_str()
                .or(workspace["path"].as_str())
                .ok_or_else(|| invalid("fleet_workspace_required"))?;
            if !std::path::Path::new(cwd).is_absolute()
                || !fleet.everyone().await.iter().any(|p| p.host == host)
            {
                return Err(invalid("fleet_workspace_invalid"));
            }
            if workspace["path"] == cwd && workspace["node_ref"] == host {
                return Ok(Json(json!({"state":"unchanged","hostId":host,"cwd":cwd})));
            }
            let revision = current["workspace_revision"]
                .as_u64()
                .ok_or_else(|| invalid("fleet_workspace_unavailable"))?;
            let key = key.map(str::to_owned).unwrap_or_else(|| {
                browser_scope(&reference, &json!([revision, host, cwd]).to_string())
            });
            let result=peer.call("session_set_workspace",json!({"session_ref":reference,"request_key":key,"workspace":{"node_ref":host,"path":cwd}})).await;
            let observed = match result {
                Ok(v) => v,
                Err(_) => peer
                    .read("session_context", json!({"session_ref":reference}))
                    .await
                    .map_err(invalid)?,
            };
            if observed["workspace"]["node_ref"] != host || observed["workspace"]["path"] != cwd {
                return Err(invalid("fleet_workspace_unconfirmed"));
            }
            Ok(Json(json!({"state":"updated","hostId":host,"cwd":cwd})))
        }
        "stop" | "resume" => {
            let key = key.ok_or_else(|| invalid("fleet_input_id_required"))?;
            let name = if op == "stop" {
                "session_stop"
            } else {
                "session_resume"
            };
            peer.call(name, json!({"session_ref":reference,"request_key":key}))
                .await
                .map(Json)
                .map_err(invalid)
        }
        _ => Err(invalid("fleet_unsupported_control")),
    }
}
pub(super) fn receipt(key: &str, v: &Value) -> Value {
    let mut reply = json!({"inputId":key,"receipt":v});
    match v["state"].as_str().or(v["outcome"].as_str()) {
        Some("confirmed") => reply["admitted"] = json!(true),
        Some("prepared" | "admitted" | "dispatching") => reply["pending"] = json!(true),
        Some("rejected") => reply["error"] = json!("delivery rejected"),
        _ => reply["admissionUnknown"] = json!(true),
    }
    reply
}
