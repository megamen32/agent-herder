//! Direct Streamable HTTP binding for the MCP Events extension's push mode.
//! rmcp handles ordinary MCP methods; its custom request hook returns a single
//! result and cannot attach an Events SSE stream to the originating POST.

use crate::oauth::OAuthService;
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{header, HeaderMap, Method, StatusCode},
    middleware::Next,
    response::{sse::Event, IntoResponse, Response, Sse},
    Json,
};
use herder::{
    application::coordination::{
        channel::{validate_member, validate_topic, visible, visible_to, Channel, Post},
        channel_store::ChannelStore,
    },
    mcp::catalog_watch::Closing,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{collections::VecDeque, convert::Infallible, path::PathBuf, sync::Arc, time::Duration};
use tokio::{
    sync::{OwnedSemaphorePermit, Semaphore},
    time::Instant,
};

pub(crate) const EXTENSION: &str = "io.modelcontextprotocol/events";
const NAME: &str = "mailbox.received";
const VERSION: &str = "2026-07-28";
const SUBSCRIPTION: &str = "io.modelcontextprotocol/subscriptionId";
const SCAN: Duration = Duration::from_secs(2);
const REPLAY_LIMIT: u64 = 512;

#[derive(Clone)]
pub(crate) struct MailEvents {
    store: ChannelStore,
    oauth: Arc<OAuthService>,
    slots: Arc<Semaphore>,
}

impl MailEvents {
    pub(crate) fn new(store: ChannelStore, oauth: Arc<OAuthService>) -> Self {
        Self {
            store,
            oauth,
            slots: Arc::new(Semaphore::new(32)),
        }
    }

    async fn read(&self, path: PathBuf) -> Option<Channel> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || store.read(&path))
            .await
            .ok()?
            .ok()
    }
}

#[derive(Deserialize)]
struct Subscription {
    name: String,
    arguments: Audience,
    cursor: Option<String>,
    #[serde(rename = "maxAgeMs")]
    max_age_ms: Option<u64>,
    #[serde(rename = "heartbeatMs")]
    heartbeat_ms: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Audience {
    topic: String,
    recipient: String,
}

impl Audience {
    fn cursor(&self, seq: u64) -> String {
        format!("v1:{}:{}:{seq}", self.topic, self.recipient)
    }

    fn position(&self, cursor: &str) -> Option<u64> {
        let (prefix, seq) = cursor.rsplit_once(':')?;
        let seq = seq.parse().ok()?;
        (self.cursor(seq).rsplit_once(':')?.0 == prefix).then_some(seq)
    }

    fn receives(&self, post: &Post, now_ms: i64) -> bool {
        post.from != self.recipient
            && visible(post, now_ms)
            && visible_to(post, Some(&self.recipient))
            && (post.to.is_empty() || post.to.contains(&self.recipient))
    }
}

fn descriptor() -> Value {
    json!({
        "resultType": "complete",
        "events": [{
            "name": NAME, "title": "Mailbox letter received",
            "description": "A new broadcast or directly addressed letter, excluding the recipient's own letters. Read its body with mailbox_read.",
            "delivery": ["push"],
            "inputSchema": {"type":"object", "additionalProperties":false,
                "required":["topic","recipient"], "properties":{
                    "topic":{"type":"string"}, "recipient":{"type":"string"}
                }},
            "payloadSchema": {"type":"object", "required":["topic","letter"], "properties":{
                "topic":{"type":"string"}, "letter":{"type":"integer"}
            }}
        }]
    })
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let value = values.next()?.to_str().ok()?;
    values.next().is_none().then_some(value)
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    let (scheme, key) = header_value(headers, "authorization")?.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("Bearer") && !key.is_empty()).then_some(key)
}

fn error(status: StatusCode, id: &Value, code: i64, message: &str, data: Value) -> Response {
    (
        status,
        Json(json!({"jsonrpc":"2.0","id":id,
        "error":{"code":code,"message":message,"data":data}})),
    )
        .into_response()
}

fn notification(id: &Value, method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({(SUBSCRIPTION): id});
    json!({"jsonrpc":"2.0","method":method,"params":params})
}

fn ack(id: &Value, audience: &Audience, seq: u64, truncated: bool, heartbeat_ms: u64) -> Value {
    notification(
        id,
        "notifications/events/active",
        json!({
            "cursor":audience.cursor(seq),"truncated":truncated,"heartbeatMs":heartbeat_ms
        }),
    )
}

fn finish(id: &Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"result":{"resultType":"complete","_meta":{(SUBSCRIPTION):id}}})
}

// A gap never silently starts the reader over. The replay ceiling also bounds
// the number of frames held for a slow or long-disconnected consumer.
fn replay_start(channel: &Channel, after: Option<u64>, floor_ms: Option<i64>) -> (u64, bool) {
    let Some(after) = after else {
        return (channel.last_seq, false);
    };
    if after > channel.last_seq {
        return (channel.last_seq, true);
    }
    let lower = after.max(channel.last_seq.saturating_sub(REPLAY_LIMIT));
    let before_floor = |post: &&Post| {
        floor_ms.is_some_and(|floor| {
            post.at
                .as_deref()
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .is_none_or(|at| at.timestamp_millis() < floor)
        })
    };
    let start = channel
        .posts
        .iter()
        .rev()
        .take_while(|post| post.seq > lower)
        .find(before_floor)
        .map_or(lower, |post| post.seq);
    (start, start != after)
}

fn occurrences(
    id: &Value,
    audience: &Audience,
    channel: &Channel,
    after: u64,
    now: chrono::DateTime<chrono::Utc>,
) -> VecDeque<Value> {
    channel.posts[channel.posts.partition_point(|post| post.seq <= after)..].iter()
        .filter(|post| audience.receives(post, now.timestamp_millis()))
        .map(|post| notification(id, "notifications/events/event", json!({
            "eventId": format!("{}:{}", audience.topic, post.seq),
            "name":NAME,
            "timestamp":post.at.as_deref().and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .map_or_else(|| now.to_rfc3339(), |at| at.to_rfc3339()),
            "data":{"topic":audience.topic,"letter":post.seq},
            "cursor":audience.cursor(post.seq),
        }))).collect()
}

fn wants_sse(accept: &str) -> bool {
    accept
        .split(',')
        .any(|value| value.trim().eq_ignore_ascii_case("text/event-stream"))
}

pub(crate) async fn route(
    State(events): State<MailEvents>,
    request: Request,
    next: Next,
) -> Response {
    let headers = request.headers();
    let Some(method) = header_value(headers, "mcp-method")
        .filter(|m| matches!(*m, "events/list" | "events/stream"))
    else {
        return next.run(request).await;
    };
    if request.uri().path() != "/mcp" || request.method() != Method::POST {
        return next.run(request).await;
    }
    // This layer sits inside the regular host/origin and OAuth guards. Keep
    // the token only in the live stream so it can be revalidated before frames.
    let Some(token) = bearer(headers).map(str::to_owned) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let method = method.to_owned();
    let (parts, body) = request.into_parts();
    let Ok(bytes) = to_bytes(body, 16 * 1024).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(rpc) = serde_json::from_slice::<Value>(&bytes) else {
        return error(
            StatusCode::BAD_REQUEST,
            &Value::Null,
            -32700,
            "Parse error",
            Value::Null,
        );
    };
    let id = rpc["id"].clone();
    if !(id.is_string() || id.as_i64().is_some() || id.as_u64().is_some())
        || rpc["jsonrpc"] != "2.0"
    {
        return error(
            StatusCode::BAD_REQUEST,
            &Value::Null,
            -32600,
            "Invalid Request",
            Value::Null,
        );
    }
    let params = &rpc["params"];
    let meta = &params["_meta"];
    if rpc["method"] != method
        || header_value(&parts.headers, "mcp-protocol-version") != Some(VERSION)
        || meta["io.modelcontextprotocol/protocolVersion"] != VERSION
    {
        return error(
            StatusCode::BAD_REQUEST,
            &id,
            -32020,
            "HeaderMismatch",
            Value::Null,
        );
    }
    if !meta["io.modelcontextprotocol/clientCapabilities"].is_object() {
        return error(
            StatusCode::BAD_REQUEST,
            &id,
            -32602,
            "Missing client capabilities",
            Value::Null,
        );
    }
    if method == "events/list" {
        return Json(json!({"jsonrpc":"2.0","id":id,"result":descriptor()})).into_response();
    }
    if header_value(&parts.headers, "mcp-name") != params["name"].as_str()
        || header_value(&parts.headers, "mcp-name").is_none()
    {
        return error(
            StatusCode::BAD_REQUEST,
            &id,
            -32020,
            "HeaderMismatch: Mcp-Name",
            Value::Null,
        );
    }
    if !header_value(&parts.headers, "accept").is_some_and(wants_sse) {
        return StatusCode::NOT_ACCEPTABLE.into_response();
    }
    let Ok(sub) = serde_json::from_value::<Subscription>(params.clone()) else {
        return error(
            StatusCode::OK,
            &id,
            -32602,
            "Invalid subscription arguments",
            Value::Null,
        );
    };
    if sub.name != NAME {
        return error(
            StatusCode::OK,
            &id,
            -32023,
            "NotFound",
            json!({"name":sub.name}),
        );
    }
    let (Some(path), Ok(recipient)) = (
        events.store.topic_path(&sub.arguments.topic),
        validate_member(&sub.arguments.recipient),
    ) else {
        return error(
            StatusCode::OK,
            &id,
            -32602,
            "Invalid topic or recipient",
            Value::Null,
        );
    };
    let audience = Audience {
        topic: sub.arguments.topic,
        recipient: recipient.to_owned(),
    };
    let after = match sub.cursor {
        None => None,
        Some(cursor) => match audience.position(&cursor) {
            Some(seq) => Some(seq),
            None => {
                return error(
                    StatusCode::OK,
                    &id,
                    -32602,
                    "Invalid subscription cursor",
                    Value::Null,
                )
            }
        },
    };
    let Ok(slot) = events.slots.clone().try_acquire_owned() else {
        return error(
            StatusCode::OK,
            &id,
            -32025,
            "ResourceExhausted",
            json!({"limit":"subscriptions","max":32}),
        );
    };
    let Some(channel) = events.read(path.clone()).await else {
        return error(
            StatusCode::OK,
            &id,
            -32603,
            "Mailbox unavailable",
            Value::Null,
        );
    };
    let now = chrono::Utc::now();
    let floor = sub.max_age_ms.map(|age| {
        now.timestamp_millis()
            .saturating_sub(age.min(i64::MAX as u64) as i64)
    });
    let (after, truncated) = replay_start(&channel, after, floor);
    let heartbeat_ms = sub.heartbeat_ms.unwrap_or(30_000).clamp(5_000, 30_000);
    let mut frames = occurrences(&id, &audience, &channel, after, now);
    frames.push_front(ack(&id, &audience, after, truncated, heartbeat_ms));
    let stream = futures_util::stream::unfold(
        Stream {
            events,
            audience,
            path,
            token,
            id,
            frames,
            _slot: slot,
            seq: channel.last_seq,
            heartbeat: Duration::from_millis(heartbeat_ms),
            heartbeat_ms,
            last: Instant::now(),
            closing: parts.extensions.get::<Closing>().cloned(),
            ended: false,
        },
        |mut stream| async move {
            let frame = stream.next().await?;
            Some((
                Ok::<_, Infallible>(Event::default().data(frame.to_string())),
                stream,
            ))
        },
    );
    let mut response = Sse::new(stream).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
        .headers_mut()
        .insert("x-accel-buffering", "no".parse().unwrap());
    response
}

struct Stream {
    events: MailEvents,
    audience: Audience,
    path: PathBuf,
    token: String,
    id: Value,
    frames: VecDeque<Value>,
    _slot: OwnedSemaphorePermit,
    seq: u64,
    heartbeat: Duration,
    heartbeat_ms: u64,
    last: Instant,
    closing: Option<Closing>,
    ended: bool,
}

impl Stream {
    async fn next(&mut self) -> Option<Value> {
        loop {
            if self.ended {
                return self.frames.pop_front();
            }
            if self
                .closing
                .as_ref()
                .is_some_and(|Closing(closing)| *closing.borrow())
            {
                self.ended = true;
                return Some(finish(&self.id));
            }
            if !self
                .events
                .oauth
                .verify_access_token(&self.token)
                .await
                .is_ok_and(|owner| owner.is_some())
            {
                self.frames.clear();
                self.frames.push_back(finish(&self.id));
                self.ended = true;
                return Some(notification(
                    &self.id,
                    "notifications/events/terminated",
                    json!({"error":{"code":-32024,"message":"Forbidden"}}),
                ));
            }
            if let Some(frame) = self.frames.pop_front() {
                self.last = Instant::now();
                return Some(frame);
            }
            if self.last.elapsed() >= self.heartbeat {
                self.last = Instant::now();
                return Some(notification(
                    &self.id,
                    "notifications/events/heartbeat",
                    json!({"cursor":self.audience.cursor(self.seq)}),
                ));
            }
            tokio::time::sleep(SCAN.min(self.heartbeat.saturating_sub(self.last.elapsed()))).await;
            let Some(channel) = self.events.read(self.path.clone()).await else {
                self.frames.push_back(notification(
                    &self.id,
                    "notifications/events/error",
                    json!({"error":{"code":-32603,"message":"Mailbox unavailable"}}),
                ));
                continue;
            };
            let (after, truncated) = replay_start(&channel, Some(self.seq), None);
            self.frames = occurrences(
                &self.id,
                &self.audience,
                &channel,
                after,
                chrono::Utc::now(),
            );
            if truncated {
                self.frames.push_front(ack(
                    &self.id,
                    &self.audience,
                    after,
                    true,
                    self.heartbeat_ms,
                ));
            }
            self.seq = channel.last_seq;
        }
    }
}

#[cfg(test)]
#[path = "mail_event_stream_tests.rs"]
mod tests;
