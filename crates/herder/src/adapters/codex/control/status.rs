use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

use crate::adapters::codex::connection::{CodexConnection, RpcError};

use super::{types::*};

#[derive(Default)]
pub(super) struct StatusPaginationState {
    pub(super) pages_read: usize,
    pub(super) cursor: Option<String>,
    pub(super) seen: HashSet<String>,
}

pub(super) enum StatusPaginationObservation {
    BeforeRequest(Option<Duration>),
    Page(Value),
}

pub(super) enum StatusPaginationDecision {
    ObserveBudget,
    Request { params: Value, timeout: Duration },
    NextCursor(String),
    Complete(Result<Option<String>, RpcError>),
}

/// Decide one pagination step from data. No clock or RPC callback runs here.
pub(super) fn decide_status_pagination(
    thread_id: &str,
    turn_id: &str,
    state: &StatusPaginationState,
    observed: StatusPaginationObservation,
) -> StatusPaginationDecision {
    let malformed = |reason: &str| {
        StatusPaginationDecision::Complete(Err(RpcError::MalformedResponse {
            request_id: 0,
            reason: reason.into(),
        }))
    };
    match observed {
        StatusPaginationObservation::BeforeRequest(remaining) => {
            // The old for-loop checks its page limit before observing time.
            if state.pages_read >= LOOKUP_MAX_PAGES {
                return malformed("thread/turns/list pagination limit reached");
            }
            match remaining {
                None => StatusPaginationDecision::ObserveBudget,
                Some(timeout) if timeout.is_zero() => {
                    StatusPaginationDecision::Complete(Err(RpcError::Timeout { request_id: 0 }))
                }
                Some(timeout) => StatusPaginationDecision::Request {
                    params: json!({
                        "threadId": thread_id,
                        "cursor": state.cursor,
                        "limit": LOOKUP_PAGE_LIMIT,
                        "sortDirection": "desc",
                        "itemsView": "notLoaded",
                    }),
                    timeout,
                },
            }
        }
        StatusPaginationObservation::Page(response) => {
            let Some(turns) = response.get("data").and_then(Value::as_array) else {
                return malformed("thread/turns/list response omitted data array");
            };
            for turn in turns {
                if turn.get("id").and_then(Value::as_str) == Some(turn_id) {
                    return StatusPaginationDecision::Complete(Ok(turn
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::to_owned)));
                }
            }
            match response.get("nextCursor").and_then(Value::as_str) {
                None => StatusPaginationDecision::Complete(Ok(None)),
                Some(next) if state.seen.contains(next) => {
                    malformed("thread/turns/list repeated pagination cursor")
                }
                Some(next) => StatusPaginationDecision::NextCursor(next.to_owned()),
            }
        }
    }
}

pub(super) fn read_turn_status(
    connection: &mut CodexConnection,
    thread_id: &str,
    turn_id: &str,
    deadline: Instant,
) -> Result<Option<String>, RpcError> {
    read_turn_status_with(
        thread_id,
        turn_id,
        deadline,
        |deadline| deadline.saturating_duration_since(Instant::now()),
        |params, timeout| connection.request("thread/turns/list", params, timeout),
    )
}

// The wrapper keeps one deadline; this shell only observes and applies steps.
pub(super) fn read_turn_status_with<D: Copy>(
    thread_id: &str,
    turn_id: &str,
    deadline: D,
    mut remaining: impl FnMut(D) -> Duration,
    mut request: impl FnMut(Value, Duration) -> Result<Value, RpcError>,
) -> Result<Option<String>, RpcError> {
    let mut state = StatusPaginationState::default();
    let mut observed = StatusPaginationObservation::BeforeRequest(None);
    loop {
        match decide_status_pagination(thread_id, turn_id, &state, observed) {
            StatusPaginationDecision::ObserveBudget => {
                observed = StatusPaginationObservation::BeforeRequest(Some(remaining(deadline)));
            }
            StatusPaginationDecision::Request { params, timeout } => {
                observed = StatusPaginationObservation::Page(request(params, timeout)?);
            }
            StatusPaginationDecision::NextCursor(cursor) => {
                state.pages_read += 1;
                state.seen.insert(cursor.clone());
                state.cursor = Some(cursor);
                observed = StatusPaginationObservation::BeforeRequest(None);
            }
            StatusPaginationDecision::Complete(result) => return result,
        }
    }
}
