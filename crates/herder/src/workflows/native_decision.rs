use crate::application::claude_web_parent::limit_handoff::decide::*;
use serde_json::{Value, json};

/// Closed guest ABI. Only JSON crosses this boundary, never a host or a callback.
pub fn native_decision(call: &Value) -> Result<Value, &'static str> {
    const INVALID: &str = "invalid decision arguments";
    let args = &call["args"];
    Ok(match call["name"].as_str() {
        Some("limit.carry") => match carried_escalation(args.as_str()) {
            Carried::Fresh => json!("fresh"),
            Carried::Drain => json!("drain"),
            Carried::Finished => json!("finished"),
        },
        Some("limit.model") => {
            let create = &args["create"];
            if !create.is_object() {
                return Err(INVALID);
            }
            create_with_model(create.clone(), &model_choice(&args["route"]))
        }
        Some("limit.create") => {
            let (receipt, current, reset, deadline, previous): (Value, u64, u64, u64, u32) =
                serde_json::from_value(args.clone()).map_err(|_| INVALID)?;
            let reply = if let Some(error) = receipt["error"].as_str() {
                create_error_reply(error)
            } else {
                let effect = &receipt["effect"];
                let nested = &receipt["create"];
                if (if effect.is_null() { &nested["effect"] } else { effect }) == "pending" {
                    CreateReply::Queued
                } else {
                    CreateReply::Receipt {
                        child: nested["session_ref"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                        confirmed: nested["effect"] == "confirmed",
                        top_unknown: effect == "unknown",
                    }
                }
            };
            let deadline = if deadline == 0 { create_deadline(reset, current) } else { deadline };
            let unsettled = if reply == CreateReply::Unavailable { previous.saturating_add(1) } else { 0 };
            match create_step(&reply, current, deadline, unsettled) {
                CreateStep::Admitted(child) => json!({"kind":"admitted","child":child}),
                CreateStep::Warn(text) => json!({"kind":"warn","text":text}),
                CreateStep::Fail => json!({"kind":"fail"}),
                CreateStep::Escalate(why) => json!({"kind":"escalate","manual":why == Escalation::ManualConfirm}),
                CreateStep::Wait(ms) => json!({"kind":"wait","ms":ms,"deadline":deadline,"unsettled":unsettled}),
            }
        }
        Some("limit.reset") => {
            let (reset, admitted) = serde_json::from_value(args.clone()).map_err(|_| INVALID)?;
            json!({"reset":effective_reset(reset, admitted),"wait":reset_wait(reset, admitted)})
        }
        Some("limit.callback") => {
            let (acked, current, reset, unreadable) = serde_json::from_value(args.clone()).map_err(|_| INVALID)?;
            match callback_step(acked, current, reset, unreadable) {
                CallbackStep::Delivered => json!({"kind":"delivered"}),
                CallbackStep::Escalate => json!({"kind":"escalate"}),
                CallbackStep::Wait(ms) => json!({"kind":"wait","ms":ms}),
            }
        }
        Some("limit.escalation") => {
            let (result, attempt): (Value, u32) = serde_json::from_value(args.clone()).map_err(|_| INVALID)?;
            let reply = if let Some(error) = result["error"].as_str() {
                escalation_error_reply(error)
            } else if let Some(id) = result["id"].as_str().filter(|s| !s.is_empty()) {
                EscalationReply::Created(id.to_owned())
            } else {
                EscalationReply::Malformed
            };
            match escalation_step(&reply, attempt) {
                EscalationStep::Done(id) => json!({"kind":"done","requestId":id}),
                EscalationStep::Wait(ms) => json!({"kind":"wait","ms":ms}),
                EscalationStep::Stop(text) => json!({"kind":"stop","text":text}),
            }
        }
        _ => return Err("unknown decision"),
    })
}

#[test]
fn decision_contract() {
    for (name, args, expected) in [
        ("limit.carry", json!("done"), json!("finished")),
        ("limit.model", json!({"route":{"model":null},"create":{"model":"a"}}), json!({})),
        ("limit.create", json!([{"error":"gptadmin_outcome_unknown"},1,0,0,0]), json!({"kind":"escalate","manual":true})),
        ("limit.reset", json!([42,40]), json!({"reset":42,"wait":2})),
        ("limit.callback", json!([true,42,40,0]), json!({"kind":"delivered"})),
        ("limit.escalation", json!([{"id":"h"},1]), json!({"kind":"done","requestId":"h"})),
    ] {
        assert_eq!(native_decision(&json!({"name":name,"args":args})), Ok(expected), "{name}");
    }
    for name in ["limit.model", "limit.callback", "unknown"] {
        assert!(native_decision(&json!({"name":name,"args":false})).is_err());
    }
}
