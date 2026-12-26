//! Modern owner-bound choice status. Never use legacy choice files as proof.
use super::*;
use crate::panel::session_stop_read::{resolved_binding, verified_held};

const MESSAGE: &str = "Автопилот ждёт вашего выбора. Ответьте в этом чате, и он продолжит.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StatusQuery {
    host_id: String,
}

fn choice_message(rules: &Value, session_ref: &str) -> Option<&'static str> {
    if rules["complete"] != true {
        return None;
    }
    let mut matching = rules["rules"].as_array()?.iter().filter(|r| {
        r["kind"] == "autopilot"
            || r["rule_ref"]
                .as_str()
                .is_some_and(|id| id.starts_with("autopilot-rule:"))
    });
    let rule = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    let id = rule["rule_ref"].as_str()?.strip_prefix("autopilot-rule:")?;
    (id.len() == 64
        && id.bytes().all(|b| b.is_ascii_hexdigit())
        && rule["kind"] == "autopilot"
        && rule["rule"]["kind"] == "autopilot"
        && rule["session_ref"] == session_ref
        && rule["enabled"] == true
        && rule["phase"] == "choice"
        && rule["status"] == "choice")
        .then_some(MESSAGE)
}

pub(super) async fn get(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<StatusQuery>,
) -> Reply {
    if query.host_id.trim().is_empty() || id.trim().is_empty() || harness.trim().is_empty() {
        return Err(bad("hostId, harness and session id are required"));
    }
    let (owner, mapping) = panel.target(&harness, Some(&query.host_id), &id).await?;
    let (session_ref, instance) = resolved_binding(&query.host_id, &harness, &id, &mapping)
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "missing session binding"))?;
    let rows = owner
        .call("automation_list", json!({"session_ref": session_ref}))
        .await?;
    // Phase::Choice can survive a HumanStop. Do not promise continuation
    // without a fresh exact owner observation that the hold is clear.
    let mut message = choice_message(&rows, session_ref);
    if message.is_some() {
        let context = owner
            .call("session_context", json!({"session_ref": session_ref}))
            .await?;
        if verified_held(&query.host_id, &harness, &id, &mapping, &context) != Some(false) {
            message = None;
        }
    }
    Ok(Json(
        json!({"target":{"hostId":query.host_id,"harness":harness,"sessionId":id,"instanceRef":instance},
        "message":message}),
    ))
}
