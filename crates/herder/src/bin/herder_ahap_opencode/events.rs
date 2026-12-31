use super::*;
use herder::adapters::ahap_dispatch::connection::{Delivery, Input, Observation};
use std::{
    collections::HashMap,
    io::{BufRead, Read},
    time::Duration,
};
use tokio::sync::mpsc;

type Sender = mpsc::Sender<Option<io::Result<Input>>>;
type Inbox = HashMap<String, Option<String>>;

fn kind(native: &str) -> Option<&'static str> {
    Some(match native {
        "session.created" | "session.added" => "session.created",
        "session.deleted" | "session.removed" | "session.closed" => "session.deleted",
        "session.status" | "session.updated" | "session.idle" | "session.busy" | "session.error" => "session.updated",
        "session.execution.started" | "session.execution.start" | "turn.started" | "turn.start" => "turn.started",
        "session.execution.succeeded"
        | "session.execution.completed"
        | "session.execution.finished"
        | "turn.completed"
        | "turn.finished"
        | "turn.idle" => "turn.completed",
        "session.execution.failed"
        | "session.execution.error"
        | "session.execution.interrupted"
        | "turn.failed"
        | "turn.error" => "turn.failed",
        "session.inbox.enqueued" | "session.inbox.delivered" | "session.inbox.rejected" => "message.updated",
        s if s.starts_with("message.")
            && matches!(s.rsplit('.').next(), Some("updated" | "created" | "delta" | "completed" | "removed")) =>
        {
            "message.updated"
        }
        "permission.asked" | "permission.requested" | "permission.updated" => "permission.requested",
        "permission.replied" | "permission.resolved" | "permission.completed" => "permission.resolved",
        "model.changed" | "model.updated" => "model.changed",
        _ => return None,
    })
}

fn project(inbox: &mut Inbox, raw: &Value) -> Option<wire::HarnessEvent> {
    let native = raw.get("type").or(raw.get("event"))?.as_str()?;
    let k = kind(native)?;
    let p = raw.get("properties").unwrap_or(raw);
    let d = &p["data"];
    let info = &p["info"];
    let first = |fields: &[&Value]| fields.iter().find_map(|v| v.as_str().filter(|s| !s.is_empty()).map(str::to_owned));
    let sessions = [
        &p["sessionID"],
        &p["sessionId"],
        &p["session_id"],
        &info["sessionID"],
        &info["sessionId"],
        &p["session"]["id"],
        &d["sessionID"],
        &d["sessionId"],
        &d["aggregateID"],
    ];
    let id = first(&sessions)?;
    if !valid(&id) || !id.starts_with("ses") || sessions.iter().any(|v| !v.is_null() && **v != id) {
        return None;
    }
    let mut data = json!({"nativeType":native});
    if let Some(v) = first(&[&p["id"], &raw["id"]]) { data["nativeEventId"] = json!(v); }
    if let Some(v) = first(&[&info["parentID"], &p["parentID"]]) { data["nativeParentMessageId"] = json!(v); }
    let status = match p["status"].as_str().unwrap_or(native) {
        "busy" | "running" | "active" | "session.busy" => Some("running"),
        "idle" | "session.idle" => Some("idle"),
        "error" | "failed" | "session.error" => Some("error"),
        "waiting" | "needs_input" | "permission" => Some("needs_input"),
        "stopped" | "aborted" => Some("stopped"),
        _ => None,
    };
    let mid = first(&[&d["inboxID"], &d["inboxId"]]).filter(|v| valid(v));
    if let Some(m) = &mid {
        data["nativeInputMessageId"] = json!(m);
    }
    if let Some(v) = first(&[&p["turnId"], &p["turnID"], &info["turnId"], &d["turnId"]]) {
        data["turnId"] = json!(v);
    }
    if let Some(v) =
        first(&[&p["inputId"], &p["inputID"], &info["inputId"], &d["inputId"], &info["metadata"]["agentHerderInputId"]])
    {
        data["inputId"] = json!(v);
    }
    if native == "session.inbox.delivered" {
        if inbox.len() < 1024 || inbox.contains_key(&id) {
            inbox.entry(id.clone()).and_modify(|v| *v = None).or_insert(mid);
        }
    } else if matches!(k, "turn.started" | "turn.failed" | "turn.completed" | "session.deleted")
        && let Some(Some(m)) = inbox.remove(&id)
        && k == "turn.started"
        && data["inputId"].is_null()
        && mid.is_none()
    {
        data["inputId"] = json!(m);
        data["nativeInputMessageId"] = json!(m);
    }
    let message =
        first(&[&p["messageID"], &p["messageId"], &info["id"], &d["messageID"], &d["messageId"], &d["inboxID"]]);
    let permission = first(&[&p["permissionID"], &p["permissionId"], &d["permissionID"], &d["requestID"], &p["id"]]);
    serde_json::from_value(json!({"kind":k,"harness":"opencode","nativeType":native,"sessionId":id,
        "status":status,"messageId":message,"permissionId":permission.filter(|_| k.starts_with("permission.")),"data":data}))
    .ok()
}

fn frame(bytes: &[u8]) -> io::Result<Option<Value>> {
    let text = std::str::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData)?;
    let data = text.lines().filter_map(|s| s.strip_prefix("data:")).collect::<Vec<_>>().join("\n");
    if data.is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&data)?))
}

#[test]
fn sse_and_native_kinds() {
    assert_eq!(frame(b": heartbeat\n\n").unwrap(), None);
    assert_eq!(frame(b"data: {\r\ndata: \"x\":1}\r\n\r\n").unwrap(), Some(json!({"x":1})));
    assert!(frame(b"data: {").is_err());
    assert_eq!(kind("unknown"), None);
    for (native, expected) in [
        ("session.added", "session.created"),
        ("session.status", "session.updated"),
        ("session.removed", "session.deleted"),
        ("session.execution.started", "turn.started"),
        ("session.execution.succeeded", "turn.completed"),
        ("session.execution.interrupted", "turn.failed"),
        ("message.part.delta", "message.updated"),
        ("permission.asked", "permission.requested"),
        ("permission.replied", "permission.resolved"),
        ("model.updated", "model.changed"),
    ] {
        assert_eq!(kind(native), Some(expected));
    }
}

#[test]
fn only_one_exact_delivery_can_supply_the_next_start() {
    let mut inbox = Inbox::new();
    let mut emit = |t: &str, s: &str, input: Value| {
        let raw = json!({"type":t,"properties":{"sessionID":s,"inputId":input,
            "data":{"inboxID":if t.ends_with("delivered") {Some("inb_a")} else {None}}}});
        serde_json::to_value(project(&mut inbox, &raw).unwrap()).unwrap()["data"]["inputId"].clone()
    };
    let deliver = "session.inbox.delivered";
    let start = "session.execution.started";
    emit(deliver, "ses_a", Value::Null);
    assert_eq!(emit(start, "ses_b", Value::Null), Value::Null);
    assert_eq!(emit(start, "ses_a", Value::Null), "inb_a");
    assert_eq!(emit(start, "ses_a", Value::Null), Value::Null);
    for boundary in [deliver, "turn.completed", "turn.failed"] {
        emit(deliver, "ses_a", Value::Null);
        emit(boundary, "ses_a", Value::Null);
        assert_eq!(emit(start, "ses_a", Value::Null), Value::Null);
    }
    emit(deliver, "ses_a", Value::Null);
    assert_eq!(emit(start, "ses_a", json!("explicit")), "explicit");
}

async fn stream(mut response: reqwest::Response, tx: &Sender) -> io::Result<()> {
    let mut inbox = Inbox::new();
    let mut buf = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(io::Error::other)? {
        for b in chunk {
            if buf.len() >= 256 * 1024 {
                return Err(io::ErrorKind::InvalidData.into());
            }
            buf.push(b);
            if buf.ends_with(b"\n\n") || buf.ends_with(b"\n\r\n") {
                if let Some(v) = frame(&buf)?
                    && let Some(event) = project(&mut inbox, &v)
                {
                    tx.send(Some(Ok(Input::Event(event)))).await.map_err(|_| io::ErrorKind::BrokenPipe)?;
                }
                buf.clear();
            }
        }
    }
    Ok(())
}

async fn subscribe(peer: &OpenCodeConnection, tx: Sender) -> Reply {
    let response = tokio::time::timeout(Duration::from_secs(10), peer.subscribe_events())
        .await
        .map_err(|_| FAILED)?
        .map_err(|_| FAILED)?;
    tokio::spawn(async move {
        let notify = |kind: &str| {
            let e =
                serde_json::from_value(json!({"harness":"opencode","kind":kind,"data":{"transport":"sse"}})).unwrap();
            tx.send(Some(Ok(Input::Event(e))))
        };
        if notify("process.connected").await.is_err() {
            return;
        }
        let _ = stream(response, &tx).await;
        let _ = notify("process.disconnected").await;
    });
    Ok(Value::Null)
}

pub(super) async fn serve(profile: Profile<'static>, peer: OpenCodeConnection) -> io::Result<()> {
    let (tx, mut rx) = mpsc::channel(16);
    let stdin = tx.clone();
    std::thread::spawn(move || {
        let mut input = io::stdin().lock();
        loop {
            let mut line = Vec::new();
            let request = match input.by_ref().take(4 * 1024 * 1024 + 1).read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => Ok(Input::Request(line)),
                Err(e) => Err(e),
            };
            if stdin.blocking_send(Some(request)).is_err() {
                return;
            }
        }
        let _ = stdin.blocking_send(None);
    });
    let handle = tokio::runtime::Handle::current();
    let mode = Delivery::from_setting(env::var("AHAP_EVENT_DELIVERY").ok().as_deref());
    tokio::task::spawn_blocking(move || {
        let inputs = std::iter::from_fn(|| rx.blocking_recv().flatten());
        let invoke = |c: &Call| {
            Observation::Reply(if c.method() == "subscribeEvents" {
                handle.block_on(subscribe(&peer, tx.clone()))
            } else {
                handle.block_on(invoke(&peer, c))
            })
        };
        let output = io::stdout().lock();
        match wire::mcp::Wire::from_setting(env::var(wire::mcp::WIRE_ENV).ok().as_deref()) {
            Some(wire::mcp::Wire::Legacy) => stdio::serve_stream(&profile, mode, inputs, output, invoke),
            Some(wire::mcp::Wire::Mcp) => herder::adapters::ahap_dispatch::mcp_stdio::serve(&profile, inputs, output, invoke),
            None => Err(io::Error::new(io::ErrorKind::InvalidInput, "unknown AHAP_WIRE")),
        }
    })
    .await?
}
