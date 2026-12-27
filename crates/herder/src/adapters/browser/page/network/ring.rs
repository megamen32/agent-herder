//! Incremental browser ring, with one verified overlap before reusing old evidence.
use super::*;
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, VecDeque},
    sync::{LazyLock, Mutex},
};

const CAP: usize = RING_PAGE as usize * RING_PAGES;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Anchor {
    seq: u64,
    fingerprint: [u8; 32],
}
fn sequence(event: &Value) -> Option<u64> {
    event["seq"].as_u64().filter(|n| *n > 0)
}
impl Anchor {
    fn of(event: &Value) -> Option<Self> {
        let seq = sequence(event)?;
        // Remember the raw event's identity, even when it names no conversation.
        // The digest includes its timestamp, name and all other observed fields.
        Some(Self {
            seq,
            fingerprint: Sha256::digest(serde_json::to_vec(event).ok()?).into(),
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Overlap {
    Append,
    Restart,
}

fn overlap(last: Option<&Anchor>, page: &[Value]) -> Overlap {
    match last {
        None => Overlap::Append,
        Some(last) if page.first().and_then(Anchor::of).as_ref() == Some(last) => Overlap::Append,
        Some(_) => Overlap::Restart,
    }
}

#[derive(Default)]
struct Ring {
    anchor: Option<Anchor>,
    events: VecDeque<Value>,
}
type SharedRing = Arc<tokio::sync::Mutex<Ring>>;
static RINGS: LazyLock<Mutex<HashMap<String, SharedRing>>> = LazyLock::new(Mutex::default);

struct Update {
    anchor: Option<Anchor>,
    events: Vec<Value>,
}
enum WalkError {
    Restart,
    Unavailable,
}

fn keep(event: &Value) -> bool {
    event["data"]["conversationId"].is_string()
        || event["name"]
            .as_str()
            .is_some_and(|n| n == "dropped" || n.ends_with(".dropped"))
}

/// A walk stages new evidence only. A failed or interrupted walk never commits a cursor.
async fn walk(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    browser: &str,
    mut anchor: Option<Anchor>,
) -> Result<Update, WalkError> {
    let mut events = Vec::new();
    let mut remaining = CAP;
    let (mut since, mut legacy) = (0, false);
    while remaining > 0 {
        let repeated = usize::from(anchor.is_some());
        let cursor = anchor.as_ref().map_or(since, |last| last.seq - 1);
        let limit = (remaining + repeated).min(RING_PAGE as usize);
        let reply = call_mcp(
            mcp.clone(),
            "browser_script_events",
            json!({"browserId":browser,"since":cursor,"waitMs":0,"limit":limit}),
        )
        .await
        .map_err(|_| WalkError::Unavailable)?;
        let page = reply["events"]
            .as_array()
            .filter(|rows| rows.len() <= limit)
            .ok_or(WalkError::Unavailable)?;
        if overlap(anchor.as_ref(), page) == Overlap::Restart {
            return Err(WalkError::Restart);
        }
        let fresh = &page[repeated..];
        if fresh.is_empty() {
            break;
        }
        if !legacy {
            let mut last = anchor.as_ref().map_or(0, |a| a.seq);
            for item in fresh {
                let Some(next) = sequence(item) else {
                    // Old or malformed evidence can be returned by a full read,
                    // but can never be used to reuse a cached ring.
                    if anchor.is_some() {
                        return Err(WalkError::Restart);
                    }
                    legacy = true;
                    break;
                };
                if next <= last {
                    return Err(WalkError::Unavailable);
                }
                last = next;
            }
            anchor = if legacy {
                None
            } else {
                Some(
                    Anchor::of(fresh.last().ok_or(WalkError::Unavailable)?)
                        .ok_or(WalkError::Unavailable)?,
                )
            };
        }
        remaining -= fresh.len();
        events.extend(fresh.iter().filter(|item| keep(item)).cloned());
        if page.len() < limit {
            break;
        }
        if legacy {
            let next = reply["next"].as_u64().unwrap_or(cursor);
            if next <= cursor {
                break;
            }
            since = next;
        }
    }
    Ok(Update { anchor, events })
}

pub(super) async fn read(
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    browser: &str,
    chat: &str,
) -> Option<Vec<Value>> {
    let ring = RINGS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(browser.to_owned())
        .or_default()
        .clone();
    let mut ring = ring.lock().await;
    let (update, replace) = match walk(mcp.clone(), browser, ring.anchor.clone()).await {
        Ok(update) => (update, false),
        Err(WalkError::Restart) => (walk(mcp, browser, None).await.ok()?, true),
        Err(WalkError::Unavailable) => return None,
    };
    if update.anchor.is_none() {
        // No raw cursor to prove reuse. Do not retain any old evidence.
        *ring = Ring::default();
        return Some(
            update
                .events
                .into_iter()
                .filter(|event| about(event, chat))
                .collect(),
        );
    }
    if replace {
        ring.events.clear();
    }
    ring.anchor = update.anchor;
    ring.events.extend(update.events);
    while ring.events.len() > CAP {
        ring.events.pop_front();
    }
    Some(
        ring.events
            .iter()
            .filter(|event| about(event, chat))
            .cloned()
            .collect(),
    )
}
