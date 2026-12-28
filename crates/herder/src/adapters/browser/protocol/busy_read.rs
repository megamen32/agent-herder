//! A read that arrives while a call is in flight (a long send, an anchor that does not load) is answered from the tab that
//! already shows the chat, when there is one: the page cache of a mounted tab needs neither the anchor nor the write path
//! of the runner, so reading one chat does not wait for writing into another. A chat that no tab shows is not opened here.
use super::{Config, RpcError, Value, limit, session_id};
use std::time::Duration;

/// The longest the read of a mounted tab may take while another call is in flight.
const BUDGET: Duration = Duration::from_secs(3);

/// Pure: the reads this path may answer: a plain read of a chat's messages (no recovery of an input).
pub(super) fn answerable(params: &Value) -> Option<(usize, bool)> {
    if params.get("recoverInputId").is_some() { return None; }
    let observation = match params.get("includeIndexObservation") {
        None => false,
        Some(value) => value.as_bool()?,
    };
    if params.get("limit").and_then(Value::as_u64).is_some_and(|n| n > 200) { return None; }
    let size = limit(params.get("limit"), 100, 200).ok()?;
    Some((size, observation))
}

/// The messages of the chat from a mounted tab, shaped as `getSessionMessages` answers; `None` when no tab shows it, the turn
/// of the chat is running (its tab is not claimed by a read) or the read fails: the caller then answers as busy.
pub(super) async fn passive(config: &Config, params: &Value) -> Option<Value> {
    if config.provider != super::Provider::ChatGpt || config.bezbrowser.is_none() { return None; }
    let (size, observation) = answerable(params)?;
    let session = session_id(params).ok()?;
    let remote = super::Sessions::cached_route(config, session).ok()?;
    let read = async {
        let mut page = super::super::sessions::completed::mounted_page(config, &remote).await.ok()??;
        // The three-second read while a write is in flight keeps its former
        // one-page Dot behavior. `before` pagination belongs only to a
        // normal bounded read on the runner, never this busy path.
        let rows = match &mut page {
            super::super::port::Page::ChatGpt(reader) if crate::adapters::chatgpt::dots::is_session(&remote) => {
                let roots = super::super::sessions::tasks::child_roots(config, &remote);
                reader.room_snapshot(&remote, &roots).await.ok().map(|snapshot| Value::Array(super::super::port::chatgpt_values(snapshot.messages, session, size)))
            }
            _ => page.messages(&remote, session, size).await.ok(),
        };
        page.release().await;
        rows
    };
    let rows = tokio::time::timeout(BUDGET, read).await.ok()??;
    super::methods::message_response(rows, observation).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_a_plain_read_of_messages_is_answered_from_a_mounted_tab() {
        assert_eq!(answerable(&json!({"id":"c"})), Some((100, false)));
        assert_eq!(answerable(&json!({"id":"c","limit":20,"includeIndexObservation":true})), Some((20, true)));
        assert_eq!(answerable(&json!({"id":"c","recoverInputId":"k"})), None, "a recovery of an input needs the writer's path");
        assert_eq!(answerable(&json!({"id":"c","includeIndexObservation":"yes"})), None);
        assert_eq!(answerable(&json!({"id":"c","limit":201})), None);
        let _ = RpcError::Busy;
    }
}
