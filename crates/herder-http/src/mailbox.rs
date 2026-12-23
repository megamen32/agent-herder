//! Public mailbox pages. They sit outside owner authentication: the key in
//! the link is the permission, checked by `mailbox_page`.

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use herder::{
    application::{
        coordination::{
            channel::retry_after,
            channel_store::ChannelStore,
            mailbox::Context,
            mailbox_page::{Page, Params, handle},
            mailbox_wake,
        },
        scoped_stop::mcp_task_server::ScopedTaskServer,
    },
    mcp::catalog,
};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc, time::Duration};

pub fn router(store: ChannelStore) -> Router {
    Router::new()
        .route("/mailbox/{*path}", get(open).post(open))
        .layer(DefaultBodyLimit::max(128 * 1024))
        .with_state(store)
}

/// Body parameters win over the query; JSON and form bodies are both fine.
fn merge(mut query: Params, form: bool, body: &[u8]) -> Option<Params> {
    if body.is_empty() {
        return Some(query);
    }
    if form {
        let url =
            reqwest::Url::parse(&format!("http://x/?{}", std::str::from_utf8(body).ok()?)).ok()?;
        query.extend(url.query_pairs().into_owned());
        return Some(query);
    }
    let Value::Object(fields) = serde_json::from_slice(body).ok()? else {
        return None;
    };
    for (name, value) in fields {
        let text = match value {
            Value::Null => continue,
            Value::String(text) => text,
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
            other => other.to_string(),
        };
        query.insert(name, text);
    }
    Some(query)
}

async fn open(
    State(store): State<ChannelStore>,
    Path(path): Path<String>,
    Query(query): Query<Params>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let form = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/x-www-form-urlencoded"));
    let page = match merge(query, form, &body) {
        None => Page {
            status: 400,
            body: "Send a JSON object or a form.\n".into(),
        },
        Some(params) => tokio::task::spawn_blocking(move || {
            Context::now("link".into()).map(|context| handle(&store, &path, &params, &context))
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(Page {
            status: 503,
            body: "The mailbox did not answer. Retry with the same nonce.\n".into(),
        }),
    };
    (
        StatusCode::from_u16(page.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::REFERRER_POLICY, "no-referrer"),
            (
                header::HeaderName::from_static("x-robots-tag"),
                "noindex, nofollow",
            ),
        ],
        page.body,
    )
        .into_response()
}

/// How often the topic files are checked for letters that should wake someone.
const WAKE_TICK: Duration = Duration::from_secs(15);
/// Every Nth tick reads all topics again, for hourly re-wakes.
const FULL_SCAN_TICKS: u64 = 40;

/// Delivers due wakes through `deliver` (arguments of `deliver_message`) for
/// as long as the server runs. Failed ones are retried, then recorded.
pub async fn wake_loop<F, R>(store: ChannelStore, tick: Duration, deliver: F)
where
    F: Fn(Value) -> R,
    R: Future<Output = Result<(), String>>,
{
    let mut scan = mailbox_wake::Scan::default();
    // (topic, member) -> failures so far and when to try again.
    let mut failed: BTreeMap<(String, String), (usize, i64)> = BTreeMap::new();
    for round in 0u64.. {
        let store_ = store.clone();
        let full = !failed.is_empty() || round.is_multiple_of(FULL_SCAN_TICKS);
        let scanned = tokio::task::spawn_blocking(move || {
            let context = Context::now("wake".into())?;
            let due = scan.due(&store_, context.now_ms, full);
            Ok::<_, std::io::Error>((scan, due?, context))
        })
        .await;
        let (due, context) = match scanned {
            Ok(Ok((next, due, context))) => {
                scan = next;
                (due, context)
            }
            _ => {
                scan = mailbox_wake::Scan::default();
                tokio::time::sleep(tick).await;
                continue;
            }
        };
        let current = |topic: &String, member: &String| {
            due.iter()
                .any(|d| d.topic == *topic && d.wake.member == *member)
        };
        failed.retain(|(topic, member), _| current(topic, member));
        for wake in &due {
            let id = (wake.topic.clone(), wake.wake.member.clone());
            let failures = match failed.get(&id) {
                Some((_, at)) if context.now_ms < *at => continue,
                Some((failures, _)) => *failures,
                None => 0,
            };
            let Some(args) = mailbox_wake::delivery(&store, wake, &context) else {
                continue;
            };
            let reason = deliver(args).await.err();
            if let Some(reason) = &reason {
                eprintln!(
                    "mailbox wake failed topic={} member={} reason={reason}",
                    wake.topic, wake.wake.member
                );
                if let Some(delay) = retry_after(failures + 1) {
                    failed.insert(id, (failures + 1, context.now_ms + delay));
                    continue;
                }
            }
            failed.remove(&id);
            let _ = mailbox_wake::record(&store, wake, reason.as_deref(), context.now_ms);
        }
        tokio::time::sleep(tick).await;
    }
}

/// Starts waking through the owner's own `deliver_message`.
pub fn spawn_waker(store: ChannelStore, server: Arc<ScopedTaskServer>) {
    tokio::spawn(wake_loop(store, WAKE_TICK, move |args| {
        let server = server.clone();
        async move {
            let request = catalog::dispatch("deliver_message", args)
                .map_err(|_| "invalid_arguments".to_owned())?;
            let result = server
                .panel_call(request)
                .await
                .ok_or_else(|| "unsupported".to_owned())?;
            if result.is_error != Some(true) {
                return Ok(());
            }
            let value = result.structured_content.unwrap_or(Value::Null);
            Err(value["code"]
                .as_str()
                .unwrap_or("operation_failed")
                .to_owned())
        }
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_forms_mean_the_same() {
        let query = Params::from([("from".into(), "a".into())]);
        let json = merge(
            query.clone(),
            false,
            br#"{"text":"x y","to":["b","c"],"replyTo":2}"#,
        )
        .unwrap();
        let form = merge(query.clone(), true, b"text=x+y&to=b%2Cc&replyTo=2").unwrap();
        assert_eq!(json, form);
        assert_eq!(json["to"], "b,c");
        assert_eq!(merge(query.clone(), false, b"").unwrap(), query);
        assert_eq!(merge(query, false, b"[1]"), None);
    }
}
