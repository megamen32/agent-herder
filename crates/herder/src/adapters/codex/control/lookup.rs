use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::domain::{
    adapter::{NativeReceipt, RequestKey, SubmitError},
    address::SessionAddress,
};

use crate::adapters::codex::connection::{RpcError};

use super::{errors::*, status::*, types::*};

impl CodexControl {
    /// Hold a Herder-side queued delivery until Codex reports no running turn.
    /// The durable intent is prepared before this method is called.
    pub fn wait_for_idle(&self, target: &SessionAddress) -> Result<(), SubmitError> {
        let deadline = Instant::now() + Duration::from_secs(300);
        loop {
            self.read_snapshot_thread(target)
                .map_err(|error| SubmitError::DefinitelyNotSent { reason: error.0 })?;
            let mut state = self
                .state
                .lock()
                .map_err(|_| SubmitError::DefinitelyNotSent {
                    reason: "Codex control lock poisoned".into(),
                })?;
            let response = state
                .connection
                .request(
                    "thread/turns/list",
                    json!({
                        "threadId": target.native_session_id,
                        "cursor": null,
                        "limit": LOOKUP_PAGE_LIMIT,
                        "sortDirection": "desc",
                        "itemsView": "notLoaded"
                    }),
                    self.timeout,
                )
                .map_err(|error| SubmitError::DefinitelyNotSent {
                    reason: error.to_string(),
                })?;
            let busy = response
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| SubmitError::DefinitelyNotSent {
                    reason: "thread/turns/list response omitted data array".into(),
                })?
                .iter()
                .any(|turn| turn.get("status").and_then(Value::as_str) == Some("inProgress"));
            drop(state);
            if !busy {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "Codex turn remained busy while queued delivery waited".into(),
                });
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Search only native `userMessage.clientId` values. A miss or ambiguity
    /// never authorizes another submit. The caller may persist a unique Found receipt.
    pub fn lookup_request(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<RequestReceiptLookup, RequestLookupError> {
        if target.instance != self.instance || target.native_session_id.is_empty() {
            return Err(RequestLookupError::InvalidTarget);
        }
        if key.0.is_empty() || key.0.len() > 4096 {
            return Err(RequestLookupError::InvalidRequestKey);
        }
        let mut state = self.state.lock().map_err(|_| {
            RequestLookupError::InvalidResponse("connection lock is poisoned".into())
        })?;
        if self.process.socket_path.is_some() && state.connection.unavailable() {
            // A lost submit ACK may close the proxy. Reconnect only to read the
            // original clientUserMessageId from the same verified native profile.
            state.connection = Self::connect(&self.process, self.timeout).map_err(|_| {
                RequestLookupError::InvalidResponse("Codex receipt connection unavailable".into())
            })?;
        }
        let mut cursor: Option<String> = None;
        let mut seen_cursors = HashSet::new();
        let mut matched_turn: Option<String> = None;
        for _ in 0..LOOKUP_MAX_PAGES {
            let mut transient_retries = 0;
            let response = loop {
                let result = state.connection.request(
                    "thread/items/list",
                    json!({
                        "threadId": target.native_session_id,
                        "cursor": cursor,
                        "limit": LOOKUP_PAGE_LIMIT,
                        "sortDirection": "desc",
                    }),
                    self.timeout,
                );
                match result {
                    Ok(response) => break response,
                    Err(error) if is_transient_lookup_error(&error) => {
                        if transient_retries >= LOOKUP_RETRY_LIMIT {
                            return Err(RequestLookupError::Rpc(error));
                        }
                        transient_retries += 1;
                        std::thread::sleep(LOOKUP_RETRY_DELAY);
                    }
                    Err(error) => return Err(RequestLookupError::Rpc(error)),
                }
            };
            match decide_page(&response, &key.0, matched_turn.as_deref(), &seen_cursors) {
                PageDecision::Found(native_id) => {
                    return Ok(RequestReceiptLookup::Found(NativeReceipt {
                        target: target.clone(),
                        native_id,
                    }));
                }
                PageDecision::NotFound => return Ok(RequestReceiptLookup::NotFound),
                PageDecision::Ambiguous => return Ok(RequestReceiptLookup::Ambiguous),
                PageDecision::Invalid(reason) => {
                    return Err(RequestLookupError::InvalidResponse(reason));
                }
                PageDecision::Continue {
                    cursor: next,
                    matched_turn: matched,
                } => {
                    seen_cursors.insert(next.clone());
                    matched_turn = matched;
                    cursor = Some(next);
                }
            }
        }
        Err(RequestLookupError::PaginationLimit)
    }

    /// Release a write fence only on a terminal turn correlated to this exact request.
    pub fn request_finished(&self, target: &SessionAddress, key: &RequestKey) -> bool {
        let Ok(RequestReceiptLookup::Found(receipt)) = self.lookup_request(target, key) else {
            return false;
        };
        let Ok(mut state) = self.state.lock() else {
            return false;
        };
        matches!(
            read_turn_status(
                &mut state.connection,
                &target.native_session_id,
                &receipt.native_id,
                Instant::now() + self.timeout,
            )
            .ok()
            .flatten()
            .as_deref(),
            Some("completed" | "interrupted" | "failed")
        )
    }

    /// Classify one exact request-key read for a mailbox waker.
    pub fn request_delivery_state(&self, target: &SessionAddress, key: &RequestKey) -> Result<RequestDeliveryState, RequestLookupError> {
        match self.lookup_request(target, key)? {
            RequestReceiptLookup::Found(receipt) => {
                let mut state = self.state.lock().map_err(|_| RequestLookupError::InvalidResponse("connection lock is poisoned".into()))?;
                let status = read_turn_status(&mut state.connection, &target.native_session_id, &receipt.native_id, Instant::now() + self.timeout)
                    .map_err(RequestLookupError::Rpc)?
                    .ok_or_else(|| RequestLookupError::InvalidResponse("matched turn omitted status".into()))?;
                classify_delivery(true, Some(status.as_str()), false).map_err(RequestLookupError::InvalidResponse)
            }
            RequestReceiptLookup::NotFound => {
                let mut state = self.state.lock().map_err(|_| RequestLookupError::InvalidResponse("connection lock is poisoned".into()))?;
                let busy = thread_is_busy(&mut state.connection, &target.native_session_id, self.timeout).map_err(RequestLookupError::Rpc)?;
                classify_delivery(false, None, busy).map_err(RequestLookupError::InvalidResponse)
            }
            RequestReceiptLookup::Ambiguous => Err(RequestLookupError::InvalidResponse("request key matched multiple turns".into())),
        }
    }
}

fn thread_is_busy(connection: &mut super::connection::CodexConnection, thread_id: &str, timeout: std::time::Duration) -> Result<bool, RpcError> {
    let response = connection.request("thread/turns/list", json!({"threadId": thread_id, "cursor": null, "limit": LOOKUP_PAGE_LIMIT, "sortDirection": "desc", "itemsView": "notLoaded"}), timeout)?;
    let turns = response.get("data").and_then(Value::as_array).ok_or_else(|| RpcError::MalformedResponse { request_id: 0, reason: "thread/turns/list response omitted data array".into() })?;
    Ok(turns.iter().any(|turn| matches!(turn.get("status").and_then(Value::as_str), Some("inProgress" | "running" | "active"))))
}

fn classify_delivery(found: bool, turn_status: Option<&str>, busy: bool) -> Result<RequestDeliveryState, String> {
    if found {
        return match turn_status {
            Some("completed" | "interrupted" | "failed") => Ok(RequestDeliveryState::Delivered),
            Some(_) => Ok(RequestDeliveryState::Running),
            None => Err("matched turn omitted status".into()),
        };
    }
    Ok(if busy { RequestDeliveryState::Running } else { RequestDeliveryState::MissingAfterTurn })
}

/// Decision taken from one page of `thread/items/list` rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum PageDecision {
    /// The correlation value belongs to exactly one native turn and no page is left.
    Found(String),
    /// No page exposed the correlation value and no page is left.
    NotFound,
    /// More than one native turn used the same correlation value.
    Ambiguous,
    /// The page or its pagination cursor is malformed.
    Invalid(String),
    /// More pages exist; continue with this cursor and the turn matched so far.
    Continue {
        cursor: String,
        matched_turn: Option<String>,
    },
}

/// Decide what one page of `thread/items/list` means for the lookup.
///
/// Pure: the decision reads only the page JSON, the request key, the turn
/// matched so far and the cursors already seen.
pub(super) fn decide_page(
    page: &Value,
    key: &str,
    matched_turn: Option<&str>,
    seen_cursors: &HashSet<String>,
) -> PageDecision {
    let Some(rows) = page.get("data").and_then(Value::as_array) else {
        return PageDecision::Invalid("missing data array".into());
    };
    let mut matched = matched_turn.map(str::to_owned);
    for row in rows {
        let Some(item) = row.get("item") else {
            return PageDecision::Invalid("item row omitted item".into());
        };
        if item.get("type").and_then(Value::as_str) != Some("userMessage")
            || item.get("clientId").and_then(Value::as_str) != Some(key)
        {
            continue;
        }
        let Some(turn_id) = row
            .get("turnId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            return PageDecision::Invalid("matching user message omitted turnId".into());
        };
        if matched.as_ref().is_some_and(|prior| prior.as_str() != turn_id) {
            return PageDecision::Ambiguous;
        }
        matched = Some(turn_id.to_owned());
    }
    match page
        .get("nextCursor")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    {
        None => match matched {
            Some(native_id) => PageDecision::Found(native_id),
            None => PageDecision::NotFound,
        },
        Some(next) if seen_cursors.contains(next) => {
            PageDecision::Invalid("repeated pagination cursor".into())
        }
        Some(next) => PageDecision::Continue {
            cursor: next.to_owned(),
            matched_turn: matched,
        },
    }
}

/// The transient native answer that the lookup retries before giving up.
pub(super) fn is_transient_lookup_error(error: &RpcError) -> bool {
    match error {
        RpcError::Remote { code: Some(-32601), message, .. } => {
            message == "thread/items/list is not supported yet"
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod delivery_state_tests {
    use super::*;

    #[test]
    fn classifies_exact_request_and_terminal_turn_state() {
        assert_eq!(
            classify_delivery(true, Some("completed"), false).unwrap(),
            RequestDeliveryState::Delivered
        );
        assert_eq!(
            classify_delivery(true, Some("inProgress"), true).unwrap(),
            RequestDeliveryState::Running
        );
        assert_eq!(
            classify_delivery(false, None, false).unwrap(),
            RequestDeliveryState::MissingAfterTurn
        );
        assert!(classify_delivery(true, None, false).is_err());
    }
}
