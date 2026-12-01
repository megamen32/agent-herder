//! Replay panel invalidations inside one authenticated owner router.
use axum::{
    Extension, Json,
    extract::Query,
    http::HeaderMap,
    response::sse::{Event, KeepAlive, Sse},
};
use futures_util::{Stream, stream};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::VecDeque, convert::Infallible, time::Duration};
use tokio::sync::watch;

#[derive(Clone)]
pub(super) struct Journal(watch::Sender<VecDeque<Value>>);
impl Journal {
    pub fn new() -> Self {
        Self(watch::channel(VecDeque::new()).0)
    }
    pub fn changed(&self, uri: &str) {
        self.0.send_modify(|rows|{
            let sequence=latest(rows)+1;
            if rows.len()==2000 {rows.pop_front();}
            rows.push_back(json!({"kind":"sessions","uri":uri,"action":"changed","sequence":sequence,"revision":sequence,"at":chrono::Utc::now().to_rfc3339()}));
        });
    }
}
fn latest(rows: &VecDeque<Value>) -> u64 {
    rows.back()
        .and_then(|r| r["sequence"].as_u64())
        .unwrap_or(0)
}
fn oldest(rows: &VecDeque<Value>) -> Option<u64> {
    rows.front().and_then(|r| r["sequence"].as_u64())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Params {
    after: Option<u64>,
    limit: Option<usize>,
    uri_prefix: Option<String>,
}

pub(super) async fn list(
    Extension(journal): Extension<Journal>,
    Query(q): Query<Params>,
) -> Json<Value> {
    let rows = journal.0.borrow();
    let after = q.after.unwrap_or(0);
    let events: Vec<_> = rows
        .iter()
        .filter(|r| {
            r["sequence"].as_u64() > Some(after)
                && r["uri"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with(q.uri_prefix.as_deref().unwrap_or(""))
        })
        .take(q.limit.unwrap_or(500).clamp(1, 2000))
        .collect();
    Json(
        json!({"afterSequence":after,"oldestSequence":oldest(&rows),"latestSequence":latest(&rows),"truncated":oldest(&rows).is_some_and(|n|after<n-1),"events":events}),
    )
}

pub(super) async fn subscribe(
    Extension(journal): Extension<Journal>,
    headers: HeaderMap,
    Query(q): Query<Params>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let after = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .or(q.after)
        .unwrap_or(0);
    let rx = journal.0.subscribe();
    let stream = stream::unfold(
        (rx, after, true),
        |(mut rx, mut after, initial)| async move {
            if initial {
                return Some((
                    Ok(Event::default().retry(Duration::from_millis(1500))),
                    (rx, after, false),
                ));
            }
            loop {
                let event = {
                    let rows = rx.borrow_and_update();
                    let last = latest(&rows);
                    if after > last || oldest(&rows).is_some_and(|n| after < n - 1) {
                        after = last;
                        Some(Event::default().id(last.to_string()).data(json!({"control":"reset","latestSequence":last,"oldestSequence":oldest(&rows)}).to_string()))
                    } else {
                        rows.iter()
                            .find(|r| r["sequence"].as_u64() > Some(after))
                            .map(|r| {
                                after = r["sequence"].as_u64().unwrap();
                                Event::default().id(after.to_string()).data(r.to_string())
                            })
                    }
                };
                if let Some(event) = event {
                    return Some((Ok(event), (rx, after, false)));
                }
                rx.changed().await.ok()?;
            }
        },
    );
    Sse::new(stream).keep_alive(KeepAlive::default())
}
