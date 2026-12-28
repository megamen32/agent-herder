//! Read an already admitted recovery from the exact native thread. Turn pages
//! contain metadata only. Item reads are limited to the receipted and latest turns.

use super::{
    CodexConnection, NativeReceipt, RECOVERY_ITEM_PAGE_SIZE, RecoveryFailure, THREAD_PAGE_SIZE,
    is_retry_limit, native_turn_trigger, recovery_failure, required_string,
};
use crate::adapters::codex::read::{CodexReadError, CodexReadError::InvalidReceipt, ReceiptCursor};
use crate::domain::adapter::Observation;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

enum ReceiptStage<'a> {
    BeforeRpc {
        remaining: Duration,
    },
    Thread {
        expected: &'a str,
        response: &'a Value,
    },
    Turns {
        found: Option<(&'a Value, &'a Value)>,
        key: &'a str,
    },
    CompletedUsers(&'a [Value]),
    StagedUsers {
        users: &'a [Value],
        key: &'a str,
    },
    Composer(Option<&'a str>),
    OriginalUsers {
        users: &'a [Value],
        key: &'a str,
    },
    FollowupUsers {
        admitted: &'a Value,
        users: &'a [Value],
    },
    HeadRow {
        latest: &'a Value,
        observed: &'a [Value],
    },
}

#[derive(Debug, PartialEq, Eq)]
enum ReceiptDecision {
    Rpc(Duration),
    Deadline,
    Invalid(&'static str),
    ReadTurns,
    Pending,
    Unknown,
    Confirmed,
    ReadCompletedUsers,
    ReadStagedUsers,
    ReadComposer(String),
    ReadOriginalUsers,
    ReadFollowupUsers(Value),
    RecheckHead,
}

/// Classify only facts already observed by the adapter. A budget is observed
/// immediately before the next RPC; a received Pending is never replaced by a
/// later clock check. Duration preserves the existing sub-millisecond budget.
fn classify_recovery_receipt(stage: ReceiptStage<'_>) -> ReceiptDecision {
    use ReceiptDecision::*;
    match stage {
        ReceiptStage::BeforeRpc { remaining } => {
            if remaining.is_zero() {
                Deadline
            } else {
                Rpc(remaining)
            }
        }
        ReceiptStage::Thread { expected, response } => {
            if response
                .get("thread")
                .is_some_and(|thread| thread["id"] == expected)
            {
                ReadTurns
            } else {
                Invalid("Codex receipt thread identity mismatch")
            }
        }
        ReceiptStage::Turns { found, key } => {
            let Some((latest, old)) = found else {
                return Unknown;
            };
            match old["status"].as_str() {
                Some("inProgress") => return Pending,
                Some("completed") => return ReadCompletedUsers,
                Some("failed") if old["id"] == latest["id"] && staged_recovery_key(key) => {
                    return ReadStagedUsers;
                }
                Some("failed") if superseding_429(old, latest) => {}
                Some("interrupted") if superseding_interruption(old, latest) => {}
                _ => return Unknown,
            }
            match required_string(latest, "id") {
                Some(id) => ReadComposer(id.to_owned()),
                None => Invalid("missing Codex latest turn"),
            }
        }
        ReceiptStage::CompletedUsers(users) => {
            if users.is_empty() {
                Unknown
            } else {
                Confirmed
            }
        }
        ReceiptStage::StagedUsers { users, key } => {
            if matches!(users, [user] if required_string(user, "id").is_some() && user["clientId"] == key)
            {
                Confirmed
            } else {
                Unknown
            }
        }
        ReceiptStage::Composer(trigger) => {
            if trigger == Some("composer") {
                ReadOriginalUsers
            } else {
                Unknown
            }
        }
        ReceiptStage::OriginalUsers { users, key } => match users {
            [user] if required_string(user, "id").is_some() && user["clientId"] == key => {
                ReadFollowupUsers(user.clone())
            }
            _ => Unknown,
        },
        ReceiptStage::FollowupUsers { admitted, users } => match users {
            [followup]
                if required_string(followup, "id").is_some()
                    && followup["id"] != admitted["id"]
                    && (followup["clientId"].is_null()
                        || required_string(followup, "clientId")
                            .is_some_and(|id| !id.starts_with("codex-recovery:"))) =>
            {
                RecheckHead
            }
            _ => Unknown,
        },
        ReceiptStage::HeadRow { latest, observed } => {
            if observed == std::slice::from_ref(latest) {
                Confirmed
            } else {
                Unknown
            }
        }
    }
}

fn read_rpc(
    connection: &mut CodexConnection,
    method: &str,
    params: Value,
    deadline: Instant,
) -> Result<Value, CodexReadError> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    let timeout = match classify_recovery_receipt(ReceiptStage::BeforeRpc { remaining }) {
        ReceiptDecision::Rpc(timeout) => timeout,
        ReceiptDecision::Deadline => return Err(CodexReadError::ReceiptDeadline),
        _ => unreachable!("receipt RPC budget decision"),
    };
    Ok(connection.request(method, params, timeout)?)
}

fn rows(page: &Value, limit: usize) -> Result<&[Value], CodexReadError> {
    page["data"]
        .as_array()
        .filter(|rows| rows.len() <= limit)
        .map(Vec::as_slice)
        .ok_or(InvalidReceipt("invalid Codex receipt page"))
}

fn next_cursor(page: &Value, seen: &mut HashSet<String>) -> Result<Option<String>, CodexReadError> {
    if page.get("nextCursor") == Some(&Value::Null) {
        return Ok(None);
    }
    page["nextCursor"]
        .as_str()
        .filter(|cursor| !cursor.is_empty())
        .filter(|cursor| seen.insert((*cursor).to_owned()))
        .map(|cursor| Some(cursor.to_owned()))
        .ok_or(InvalidReceipt("invalid Codex receipt cursor"))
}

fn turn_page(
    connection: &mut CodexConnection,
    thread: &str,
    cursor: Option<&str>,
    limit: usize,
    deadline: Instant,
) -> Result<Value, CodexReadError> {
    read_rpc(
        connection,
        "thread/turns/list",
        json!({
            "threadId":thread, "cursor":cursor, "limit":limit, "sortDirection":"desc", "itemsView":"notLoaded",
        }),
        deadline,
    )
}

fn metadata_id(turn: &Value) -> Result<&str, CodexReadError> {
    if turn["itemsView"] != "notLoaded" || !turn["items"].as_array().is_some_and(Vec::is_empty) {
        return Err(InvalidReceipt("invalid Codex receipt turn metadata"));
    }
    required_string(turn, "id").ok_or(InvalidReceipt("missing Codex turn ID"))
}

fn receipt_turns(
    connection: &mut CodexConnection,
    receipt: &NativeReceipt,
    search: &mut Option<ReceiptCursor>,
    deadline: Instant,
) -> Result<Option<(Value, Value)>, CodexReadError> {
    let thread = &receipt.target.native_session_id;
    let head_page = turn_page(connection, thread, None, 1, deadline)?;
    let [latest] = rows(&head_page, 1)? else {
        return Ok(None);
    };
    let head_id = metadata_id(latest)?;
    if head_id == receipt.native_id {
        return Ok(Some((latest.clone(), latest.clone())));
    }

    let search = match search {
        Some(saved) if saved.head_page == head_page => saved,
        _ => {
            let mut cursors = HashSet::new();
            let Some(next) = next_cursor(&head_page, &mut cursors)? else {
                return Ok(None);
            };
            search.insert(ReceiptCursor {
                head_page: head_page.clone(),
                next,
                seen_cursors: cursors,
                seen_turns: HashSet::from([head_id.to_owned()]),
            })
        }
    };
    loop {
        let page = turn_page(
            connection,
            thread,
            Some(&search.next),
            THREAD_PAGE_SIZE,
            deadline,
        )?;
        let turns = rows(&page, THREAD_PAGE_SIZE)?;
        if turns.is_empty() {
            return Ok(None);
        }
        let mut page_ids = HashSet::new();
        let mut matched = None;
        for turn in turns {
            let id = metadata_id(turn)?;
            if search.seen_turns.contains(id) || !page_ids.insert(id) {
                return Err(InvalidReceipt("ambiguous Codex receipt turn page"));
            }
            if id == receipt.native_id {
                matched = Some(turn);
            }
        }
        if let Some(turn) = matched {
            // Keep this page's cursor until the item proof finishes. A timeout
            // must lead to a fresh read of this turn's status on the next pass.
            return Ok(Some((latest.clone(), turn.clone())));
        }
        let Some(next) = next_cursor(&page, &mut search.seen_cursors)? else {
            return Ok(None);
        };
        search
            .seen_turns
            .extend(page_ids.into_iter().map(str::to_owned));
        search.next = next;
    }
}

// One user item proves ordinary admission. Two disprove a unique input on a
// failed turn. A partial scan that found only one cannot prove uniqueness.
pub(super) fn user_items(
    connection: &mut CodexConnection,
    thread: &str,
    turn: &str,
    stop_after: usize,
    deadline: Instant,
) -> Result<Vec<Value>, CodexReadError> {
    let mut users = Vec::new();
    let mut cursor = None;
    let mut seen = HashSet::new();
    loop {
        // The normal completed/ACK proof needs only the first user input.
        let limit = if stop_after == 1 && cursor.is_none() {
            1
        } else {
            RECOVERY_ITEM_PAGE_SIZE
        };
        let page = read_rpc(
            connection,
            "thread/items/list",
            json!({
                "threadId":thread, "turnId":turn, "cursor":cursor, "sortDirection":"asc", "limit":limit,
                "deferOutput":{"commandExecution":true,"mcpToolCall":true},
            }),
            deadline,
        )?;
        let items = rows(&page, limit)?;
        for row in items {
            let item = &row["item"];
            if row["turnId"] != turn || required_string(item, "type").is_none() {
                return Err(InvalidReceipt("invalid Codex receipt item binding"));
            }
            if item["type"] == "userMessage" && users.len() < stop_after {
                users.push(json!({"id":item["id"],"clientId":item["clientId"]}));
            }
        }
        if users.len() == stop_after {
            return Ok(users);
        }
        cursor = next_cursor(&page, &mut seen)?;
        if cursor.is_none() {
            return Ok(users);
        }
        if items.is_empty() {
            return Err(InvalidReceipt("empty Codex receipt continuation page"));
        }
    }
}

pub(super) fn staged_recovery_key(key: &str) -> bool {
    let Some(rest) = key.strip_prefix("codex-recovery:") else {
        return false;
    };
    let mut parts = rest.split(':');
    let Some(digest) = parts.next() else {
        return false;
    };
    let valid_digest = digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    let valid_stage = matches!(parts.next(), Some("primary" | "fallback"));
    let valid_attempt = parts
        .next()
        .is_none_or(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    valid_digest && valid_stage && valid_attempt && parts.next().is_none()
}

fn superseding_429(old: &Value, latest: &Value) -> bool {
    old["id"] != latest["id"]
        && (latest["rootTurnId"].is_null() || latest["rootTurnId"] == latest["id"])
        && [old, latest].into_iter().all(|turn| {
            recovery_failure(turn) == Some(RecoveryFailure::Throttled)
                && is_retry_limit(&turn["error"]["codexErrorInfo"])
        })
        && old["completedAt"]
            .as_u64()
            .zip(latest["startedAt"].as_u64())
            .is_some_and(|(end, start)| end <= start)
}

fn superseding_interruption(old: &Value, latest: &Value) -> bool {
    old["id"] != latest["id"]
        && (latest["rootTurnId"].is_null() || latest["rootTurnId"] == latest["id"])
        && old["status"] == "interrupted"
        && latest["status"] == "completed"
}

impl CodexConnection {
    pub(in crate::adapters::codex) fn read_admitted_receipt(
        &mut self,
        receipt: &NativeReceipt,
        key: &str,
        search: &mut Option<ReceiptCursor>,
        deadline: Instant,
    ) -> Result<Observation, CodexReadError> {
        let id = &receipt.target.native_session_id;
        let response = read_rpc(
            self,
            "thread/read",
            json!({"threadId":id,"includeTurns":false}),
            deadline,
        )?;
        match classify_recovery_receipt(ReceiptStage::Thread {
            expected: id,
            response: &response,
        }) {
            ReceiptDecision::ReadTurns => {}
            ReceiptDecision::Invalid(message) => return Err(InvalidReceipt(message)),
            _ => unreachable!("thread identity decision"),
        }
        let thread = &response["thread"];
        let unknown = Observation::Unknown {
            receipt: receipt.clone(),
        };
        let confirmed = Observation::Confirmed {
            receipt: receipt.clone(),
        };
        let turns = receipt_turns(self, receipt, search, deadline)?;
        let latest_id = match classify_recovery_receipt(ReceiptStage::Turns {
            found: turns.as_ref().map(|(latest, old)| (latest, old)),
            key,
        }) {
            ReceiptDecision::Unknown => return Ok(unknown),
            ReceiptDecision::Pending => {
                return Ok(Observation::Pending {
                    receipt: receipt.clone(),
                });
            }
            ReceiptDecision::ReadCompletedUsers => {
                let users = user_items(self, id, &receipt.native_id, 1, deadline)?;
                return Ok(
                    match classify_recovery_receipt(ReceiptStage::CompletedUsers(&users)) {
                        ReceiptDecision::Confirmed => confirmed,
                        ReceiptDecision::Unknown => unknown,
                        _ => unreachable!("completed user decision"),
                    },
                );
            }
            ReceiptDecision::ReadStagedUsers => {
                let users = user_items(self, id, &receipt.native_id, 2, deadline)?;
                return Ok(
                    match classify_recovery_receipt(ReceiptStage::StagedUsers {
                        users: &users,
                        key,
                    }) {
                        ReceiptDecision::Confirmed => confirmed,
                        ReceiptDecision::Unknown => unknown,
                        _ => unreachable!("staged user decision"),
                    },
                );
            }
            ReceiptDecision::ReadComposer(id) => id,
            ReceiptDecision::Invalid(message) => return Err(InvalidReceipt(message)),
            _ => unreachable!("receipt turn decision"),
        };
        let (latest, _) = turns.as_ref().expect("composer proof has a selected turn");
        let trigger = native_turn_trigger(self.code_home(), thread, &latest_id);
        match classify_recovery_receipt(ReceiptStage::Composer(trigger.as_deref())) {
            ReceiptDecision::ReadOriginalUsers => {}
            ReceiptDecision::Unknown => return Ok(unknown),
            _ => unreachable!("composer attribution decision"),
        }
        let old_users = user_items(self, id, &receipt.native_id, 2, deadline)?;
        let admitted = match classify_recovery_receipt(ReceiptStage::OriginalUsers {
            users: &old_users,
            key,
        }) {
            ReceiptDecision::ReadFollowupUsers(admitted) => admitted,
            ReceiptDecision::Unknown => return Ok(unknown),
            _ => unreachable!("original user decision"),
        };
        let new_users = user_items(self, id, &latest_id, 2, deadline)?;
        match classify_recovery_receipt(ReceiptStage::FollowupUsers {
            admitted: &admitted,
            users: &new_users,
        }) {
            ReceiptDecision::RecheckHead => {}
            ReceiptDecision::Unknown => return Ok(unknown),
            _ => unreachable!("followup user decision"),
        }
        // Pagination and composer attribution remain separate reads. Preserve
        // full row equality, while cursor resume still compares the full page.
        let head = turn_page(self, id, None, 1, deadline)?;
        Ok(
            match classify_recovery_receipt(ReceiptStage::HeadRow {
                latest,
                observed: rows(&head, 1)?,
            }) {
                ReceiptDecision::Confirmed => confirmed,
                ReceiptDecision::Unknown => unknown,
                _ => unreachable!("head row decision"),
            },
        )
    }
}

#[cfg(test)]
#[path = "recovery_receipt_staged_key_tests.rs"]
mod staged_key_tests;

#[cfg(test)]
#[path = "recovery_receipt_decision_tests.rs"]
mod receipt_decision_tests;
