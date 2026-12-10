//! Terminal evidence from the ChatGPT adapter's selected public branch.
//! Idle activity and text alone do not prove completion.
use super::{AhapOpenCode, valid_native_id};
use crate::{
    application::scoped_stop::wait_automation::{NativeTurn, NativeTurnStatus},
    domain::{adapter::ReadError, address::SessionAddress},
};
use serde_json::Value;
use std::collections::HashSet;

pub(super) fn read(
    adapter: &AhapOpenCode,
    target: &SessionAddress,
) -> Result<Option<NativeTurn>, ReadError> {
    Ok(observe(
        &adapter.messages(target, 200)?,
        &target.native_session_id,
    ))
}

fn observe(messages: &Value, session: &str) -> Option<NativeTurn> {
    let rows = messages.as_array()?;
    if rows.len() > 200 {
        return None;
    }
    let mut ids = HashSet::new();
    for row in rows {
        let id = row.get("id")?.as_str().filter(|id| valid_native_id(id))?;
        if !ids.insert(id)
            || row.get("nativeMessageId").and_then(Value::as_str) != Some(id)
            || row.get("sessionId").and_then(Value::as_str) != Some(session)
            || !matches!(
                row.get("role").and_then(Value::as_str),
                Some("user" | "assistant")
            )
            || row
                .get("recipient")
                .is_some_and(|recipient| recipient.as_str() != Some("all"))
        {
            return None;
        }
        if row["role"] == "assistant"
            && row
                .get("phase")
                .is_some_and(|phase| !matches!(phase.as_str(), Some("final" | "commentary")))
        {
            return None;
        }
    }

    // The branch can contain commentary between the latest input and final
    // answer. Never match an earlier answer across a newer user boundary.
    let input = rows.iter().rposition(|row| row["role"] == "user")?;
    let answer = rows.last().filter(|row| row["role"] == "assistant")?;
    if input + 1 == rows.len() || answer.get("partial") == Some(&Value::Bool(true)) {
        return None;
    }
    let turn_id = rows[input]["nativeMessageId"].as_str()?.to_owned();
    let status = answer.get("completionStatus").and_then(Value::as_str);
    let ended = answer.get("endTurn").and_then(Value::as_bool);
    if matches!(
        (status, ended),
        (Some("in_progress"), _) | (Some("finished_successfully"), Some(false))
    ) {
        return Some(NativeTurn {
            turn_id,
            status: NativeTurnStatus::Running,
            last_assistant: None,
            failure: None,
        });
    }
    if status != Some("finished_successfully")
        || ended != Some(true)
        || answer
            .get("phase")
            .is_some_and(|phase| phase.as_str() != Some("final"))
    {
        return None;
    }
    let text = answer
        .get("text")?
        .as_str()
        .filter(|text| !text.trim().is_empty())?;
    Some(NativeTurn {
        turn_id,
        status: NativeTurnStatus::Completed,
        last_assistant: Some(text.to_owned()),
        failure: None,
    })
}
