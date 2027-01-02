//! The exact live native payloads captured on
//! 2026-12-17 from the production OpenCode v2.5.1 server (127.0.0.1:4095) for
//! session ses_d7e975706ffetqpb6G4f6umJiO, fed through the real wire structs.
use super::super::*;
use serde_json::Value;

const LIVE_SESSION_BODY: &str = r#"{"data":{"id":"ses_d7e975706ffetqpb6G4f6umJiO","projectID":"71fc0dd5fb616976643f7bb15e9396172b139979","cost":0,"tokens":{"input":25855,"output":78,"reasoning":0,"cache":{"read":386005,"write":0}},"outcome":"succeeded","time":{"created":1797467449634,"updated":1797467452624,"busy":1797467449776,"idle":1797467452587},"title":"Terminal lookup QA","metadata":{"permissions":{"mode":"auto"},"openchamber":{"work":{"state":"open","openedAt":1797467449884,"openedBy":"auto"},"turn":{"endedAt":1797467452587,"durationMs":2811}}},"location":{"directory":"/home/roomhacker/agents-projects/agent-herder"}}}"#;

const LIVE_MESSAGES_BODY: &str = r#"{"data":[{"id":"msg_28168b4ab0016y6PD0FH4VVZJ2","time":{"created":1797467452587},"type":"idle","outcome":"succeeded"},{"id":"msg_28168a9e2001d4lmdlK4q9jfos","time":{"created":1797467449856,"firstToken":1797467452332,"streamed":1797467452342,"completed":1797467452580},"type":"assistant","agent":"build","model":{"id":"gpt-6.1-terra","providerID":"opencodex"},"content":[{"type":"text","text":"NP_TERMINAL_PROOF_OK","native":{"itemId":"msg_0a6e40ca3903e219016b232d3b93e887d29587b5f1858226d7","phase":"final_answer"}}],"snapshot":{"start":"e2a4ccbf1afca2ace3b0ca8b27a2044718d3746b","end":"e2a4ccbf1afca2ace3b0ca8b27a2044718d3746b","files":[]},"finish":"stop","native":{"responseId":"resp_0a6e40ca3903e219016b232d3ac8a887d2816b1d50275e778b","serviceTier":"default"},"cost":0,"tokens":{"input":25355,"output":11,"reasoning":0,"cache":{"read":6400,"write":0}}},{"id":"msg_28168a995001C1dJQGYJ2i8j8h","metadata":{"agentHerderInputId":"create-prompt:650665ddc224b85107d59c7fe14b3a41930208c2d020243854a186be797563ac"},"time":{"created":1797467449800},"text":"NoticePlace terminal-lookup QA (bounded, harmless): reply with the single marker NP_TERMINAL_PROOF_OK and stop. Do not modify anything.","type":"user"}]}"#;

#[test]
fn live_v251_session_row_carries_no_model_so_projection_is_null() {
    let value: Value = serde_json::from_str(LIVE_SESSION_BODY).unwrap();
    let wire: SessionResponseWire = serde_json::from_value(value).unwrap();
    let session = match wire {
        SessionResponseWire::Direct(session) | SessionResponseWire::Wrapped { data: session } => session,
    };
    assert_eq!(session.id, "ses_d7e975706ffetqpb6G4f6umJiO");
    // The live v2.5.1 row has no `model` member: pass-through keeps it null.
    assert!(session.model.is_none());
}

#[test]
fn schema_permitted_session_model_is_passed_through_verbatim() {
    let value: Value = serde_json::from_str(LIVE_SESSION_BODY).unwrap();
    let mut row = value["data"].as_object().unwrap().clone();
    row.insert("model".into(), serde_json::json!({"providerID": "opencodex", "id": "gpt-6.1-terra"}));
    let wire: SessionResponseWire =
        serde_json::from_value(serde_json::json!({"data": row})).unwrap();
    let session = match wire {
        SessionResponseWire::Direct(session) | SessionResponseWire::Wrapped { data: session } => session,
    };
    assert_eq!(
        session.model.and_then(SessionModelWire::qualified_id).as_deref(),
        Some("opencodex/gpt-6.1-terra"),
        "when the native row carries model, the projection exposes provider/id"
    );
}

#[test]
fn model_figures_native_assistant_keeps_explicit_variant_only() {
    for (variant, expected) in [
        (serde_json::Value::Null, "opencodex/gpt-6.1-terra"),
        (serde_json::json!("high"), "opencodex/gpt-6.1-terra#high"),
        (serde_json::json!("default"), "opencodex/gpt-6.1-terra#default"),
        (serde_json::json!("private label"), "opencodex/gpt-6.1-terra"),
    ] {
        let mut value: Value = serde_json::from_str(LIVE_MESSAGES_BODY).unwrap();
        value["data"][1]["model"]["variant"] = variant;
        let wire = parse_message_list(value, "ses_d7e975706ffetqpb6G4f6umJiO").unwrap();
        let assistant = wire.data.into_iter().filter_map(project_message)
            .find(|message| message.role == "assistant").unwrap();
        assert_eq!(assistant.model.as_deref(), Some(expected));
    }
}

#[test]
fn live_v251_assistant_row_carries_no_parentid_so_projection_is_null() {
    let wire = parse_message_list(serde_json::from_str(LIVE_MESSAGES_BODY).unwrap(), "ses_d7e975706ffetqpb6G4f6umJiO").unwrap();
    let projected: Vec<_> = wire.data.into_iter().filter_map(project_message).collect();
    let assistant = projected
        .iter()
        .find(|message| message.role == "assistant")
        .unwrap();
    assert_eq!(assistant.id, "msg_28168a9e2001d4lmdlK4q9jfos");
    assert_eq!(assistant.text, "NP_TERMINAL_PROOF_OK");
    assert_eq!(assistant.phase, Some("stop"));
    assert_eq!(assistant.completed, Some(1797467452580.0));
    // The live v2.5.1 assistant row has no `parentID` member: pass-through keeps it null.
    assert_eq!(assistant.parent_id, None);
    // The idle row is not a message and is filtered out; the user receipt survives.
    assert_eq!(projected.len(), 2);
    assert!(projected.iter().any(|message| message.id == "msg_28168a995001C1dJQGYJ2i8j8h" && message.role == "user"));
}

#[test]
fn legacy_parentid_payload_is_passed_through_verbatim() {
    let wire = parse_message_list(
        serde_json::json!({"data":[{"type":"assistant","id":"msg_assistant","parentID":"msg_28168a995001C1dJQGYJ2i8j8h","time":{"created":1.0,"completed":2.0},"content":[{"type":"text","text":"done"}],"finish":"stop"}]}),
        "ses_fixture",
    )
    .unwrap();
    let projected: Vec<_> = wire.data.into_iter().filter_map(project_message).collect();
    assert_eq!(projected[0].parent_id.as_deref(), Some("msg_28168a995001C1dJQGYJ2i8j8h"));
    let envelope = serde_json::to_value(&projected).unwrap();
    assert_eq!(envelope[0]["parent_id"], "msg_28168a995001C1dJQGYJ2i8j8h");
    assert!(envelope[0].get("input_message_ids").is_none());
    assert!(envelope[0].get("execution_turn_id").is_none());
}

#[test]
fn native_execution_ownership_is_separate_from_parent_id() {
    let wire = serde_json::from_value(serde_json::json!({
        "type": "assistant", "id": "msg_answer", "parentID": "msg_parent",
        "inputMessageIDs": ["msg_receipt", "msg_steer"], "executionTurnID": "turn_exact",
        "time": {"created": 1.0, "completed": 2.0}
    }))
    .unwrap();
    let message = serde_json::to_value(project_message(wire).unwrap()).unwrap();
    assert_eq!(message["parent_id"], "msg_parent");
    assert_eq!(
        message["input_message_ids"],
        serde_json::json!(["msg_receipt", "msg_steer"])
    );
    assert_eq!(message["execution_turn_id"], "turn_exact");
}

#[test]
fn recorded_switch_uses_the_assistant_model_not_the_session_selection() {
    let payload: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/opencode-runner/model-switched.json"
    )).unwrap();
    let audit = &payload["data"][1];
    assert_eq!(audit["type"], "model-switched");
    assert_eq!(audit["previous"]["id"], "deepseek-v4.1-flash-free");
    let assistant = payload["data"].as_array().unwrap().iter()
        .find(|row| row["type"] == "assistant").unwrap();
    assert_eq!(assistant["model"]["variant"], "high");
    let wire = parse_message_list(payload, "ses_d380b43c9ffeo5WDU3xBXL5Tc5").unwrap();
    let messages: Vec<_> = wire.data.into_iter().filter_map(project_message).collect();
    assert_eq!(messages.len(), 2, "the switch is not an answer");
    assert_eq!(messages[1].phase, Some("stop"));
    let page = serde_json::to_value(messages).unwrap();
    assert_eq!(page[1]["model"], "zai-coding-plan/glm-5.3-flash#high");
}
