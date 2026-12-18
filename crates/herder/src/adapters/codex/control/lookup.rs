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
                    Err(
                        error @ RpcError::Remote {
                            code: Some(-32601), ..
                        },
                    ) if matches!(
                        &error,
                        RpcError::Remote { message, .. }
                            if message == "thread/items/list is not supported yet"
                    ) =>
                    {
                        if transient_retries >= LOOKUP_RETRY_LIMIT {
                            return Err(RequestLookupError::Rpc(error));
                        }
                        transient_retries += 1;
                        std::thread::sleep(LOOKUP_RETRY_DELAY);
                    }
                    Err(error) => return Err(RequestLookupError::Rpc(error)),
                }
            };
            let rows = response
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| RequestLookupError::InvalidResponse("missing data array".into()))?;
            for row in rows {
                let item = row.get("item").ok_or_else(|| {
                    RequestLookupError::InvalidResponse("item row omitted item".into())
                })?;
                if item.get("type").and_then(Value::as_str) != Some("userMessage")
                    || item.get("clientId").and_then(Value::as_str) != Some(key.0.as_str())
                {
                    continue;
                }
                let turn_id = row
                    .get("turnId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| {
                        RequestLookupError::InvalidResponse(
                            "matching user message omitted turnId".into(),
                        )
                    })?
                    .to_owned();
                if matched_turn.as_ref().is_some_and(|prior| prior != &turn_id) {
                    return Ok(RequestReceiptLookup::Ambiguous);
                }
                matched_turn = Some(turn_id);
            }
            let next = response
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            match next {
                None => {
                    return Ok(match matched_turn {
                        Some(native_id) => RequestReceiptLookup::Found(NativeReceipt {
                            target: target.clone(),
                            native_id,
                        }),
                        None => RequestReceiptLookup::NotFound,
                    });
                }
                Some(next) if !seen_cursors.insert(next.clone()) => {
                    return Err(RequestLookupError::InvalidResponse(
                        "repeated pagination cursor".into(),
                    ));
                }
                Some(next) => cursor = Some(next),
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
}
