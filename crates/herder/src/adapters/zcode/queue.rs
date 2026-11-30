// Exact V4 queue control on a dedicated, existing supervisor connection.
// Declare as a child of `connection` so event reads share its private codec.
use super::{
    PROTOCOL_HEADER_SIZE, ZcodeConnection, ZcodeConnectionError as Error, ZcodeInstance,
    decode_frame, encode_request, encode_value,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;

const LIMIT: Duration = Duration::from_secs(5);
const MAX_SAFE: u64 = (1 << 53) - 1;
const MAX_BYTES: usize = 16 << 20;
const AGENT: &str = "zcode-agent";

#[derive(Serialize, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct QueueState {
    pub auto_drain: bool,
    pub base_revision: u64,
    pub pending_count: usize,
    pub oldest_queue_item_id: Option<String>,
    pub native_state: String,
    pub loaded: bool,
    pub capability: &'static str,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    session_id: String,
    revision: u64,
    seq: u64,
    log_epoch: String,
    control: Control,
    queue: Queue,
}
#[derive(Deserialize)]
struct Control {
    phase: String,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Queue {
    auto_drain: bool,
    items: Vec<Item>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    queue_item_id: String,
}

impl Snapshot {
    fn state(&self) -> QueueState {
        QueueState {
            auto_drain: self.queue.auto_drain,
            base_revision: self.revision,
            pending_count: self.queue.items.len(),
            oldest_queue_item_id: self.queue.items.first().map(|i| i.queue_item_id.clone()),
            native_state: self.control.phase.clone(),
            loaded: true,
            capability: "setAutoDrain",
        }
    }
}

fn number(v: &Value) -> Result<u64, Error> {
    v.as_u64()
        .filter(|n| *n <= MAX_SAFE)
        .ok_or(Error::ProtocolError)
}
fn string(v: &Value) -> Result<&str, Error> {
    v.as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::ProtocolError)
}

#[derive(Default)]
struct Frames {
    fragments: HashMap<(String, u64), Assembly>,
}
struct Assembly {
    count: usize,
    bytes: usize,
    crc: u32,
    received: usize,
    parts: HashMap<usize, Vec<u8>>,
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

impl Frames {
    fn fragment(&mut self, key: (String, u64), wire: &Value) -> Result<Option<Value>, Error> {
        let count =
            usize::try_from(number(&wire["fragmentCount"])?).map_err(|_| Error::ProtocolError)?;
        let index =
            usize::try_from(number(&wire["fragmentIndex"])?).map_err(|_| Error::ProtocolError)?;
        let bytes =
            usize::try_from(number(&wire["logicalBytes"])?).map_err(|_| Error::ProtocolError)?;
        let checksum = string(&wire["checksum"]["value"])?;
        let data = string(&wire["dataBase64"])?;
        if !(1..=1024).contains(&count)
            || index >= count
            || !(1..=MAX_BYTES).contains(&bytes)
            || data.len() > 4 * bytes.div_ceil(3)
            || wire["checksum"]["algorithm"] != "crc32"
            || checksum.len() != 8
            || !checksum
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::ProtocolError);
        }
        let crc = u32::from_str_radix(checksum, 16).map_err(|_| Error::ProtocolError)?;
        if self.fragments.len() >= 4 && !self.fragments.contains_key(&key) {
            return Err(Error::ProtocolError);
        }
        let a = self
            .fragments
            .entry(key.clone())
            .or_insert_with(|| Assembly {
                count,
                bytes,
                crc,
                received: 0,
                parts: HashMap::new(),
            });
        if (a.count, a.bytes, a.crc) != (count, bytes, crc) {
            return Err(Error::ProtocolError);
        }
        let part = STANDARD.decode(data).map_err(|_| Error::ProtocolError)?;
        if let Some(prev) = a.parts.get(&index) {
            if *prev != part {
                return Err(Error::ProtocolError);
            }
            return Ok(None);
        }
        a.received += part.len();
        if a.received > bytes {
            return Err(Error::ProtocolError);
        }
        a.parts.insert(index, part);
        if a.parts.len() != count {
            return Ok(None);
        }
        if a.received != bytes {
            return Err(Error::ProtocolError);
        }
        let mut joined = Vec::with_capacity(bytes);
        for i in 0..count {
            joined.extend_from_slice(&a.parts[&i]);
        }
        self.fragments.remove(&key);
        if crc32(&joined) != crc {
            return Err(Error::ProtocolError);
        }
        serde_json::from_slice(&joined)
            .map(Some)
            .map_err(|_| Error::ProtocolError)
    }

    fn accept(&mut self, wire: Value, sub: &str, id: &str) -> Result<Option<Snapshot>, Error> {
        let topic = format!("conversation/{id}");
        if wire["subscriptionId"] != sub || wire["topic"] != topic {
            return Ok(None);
        }
        let frame = match wire["kind"].as_str() {
            Some(kind @ ("complete" | "fragment")) => {
                let ordinal = number(&wire["logicalFrameOrdinal"])?;
                let key = string(&wire["logicalFrameId"])?;
                if ordinal == 0 || wire["wireVersion"] != 3 {
                    return Err(Error::ProtocolError);
                }
                if kind == "fragment" {
                    let Some(f) = self.fragment((key.into(), ordinal), &wire)? else {
                        return Ok(None);
                    };
                    f
                } else {
                    wire["frame"].clone()
                }
            }
            _ => wire,
        };
        if frame["topic"] != topic || frame["subscriptionId"] != sub {
            return Err(Error::ProtocolError);
        }
        if frame["payload"]["kind"] != "snapshot" {
            return Ok(None);
        }
        let snap: Snapshot = serde_json::from_value(frame["payload"]["snapshot"].clone())
            .map_err(|_| Error::ProtocolError)?;
        if snap.session_id != id
            || snap.revision > MAX_SAFE
            || snap.log_epoch.is_empty()
            || frame["fromSeq"] != 0
            || number(&frame["toSeq"])? != snap.seq
            || snap.queue.items.iter().any(|i| i.queue_item_id.is_empty())
        {
            return Err(Error::ProtocolError);
        }
        Ok(Some(snap))
    }
}

struct Subscription {
    conn: ZcodeConnection,
    workspace: Value,
    session: String,
    listener: u64,
    sub: Option<String>,
}
impl Subscription {
    async fn open(instance: ZcodeInstance, path: &Path, session: &str) -> Result<Self, Error> {
        let path = path
            .to_str()
            .filter(|_| path.is_absolute())
            .ok_or(Error::InvalidInstance)?;
        if session.trim().is_empty() {
            return Err(Error::InvalidInstance);
        }
        let workspace = json!({"workspacePath":path,"workspaceKey":path,"workspaceIdentity":path});
        let conn = ZcodeConnection::open(instance).await?;
        Self::attach(conn, workspace, session).await
    }
    async fn attach(
        mut conn: ZcodeConnection,
        workspace: Value,
        session: &str,
    ) -> Result<Self, Error> {
        let listener = conn.next_request_id;
        conn.next_request_id += 1;
        let mut me = Self {
            conn,
            workspace,
            session: session.into(),
            listener,
            sub: None,
        };
        me.read_loaded().await?;
        me.listener_frame(true).await?;
        Ok(me)
    }
    fn args(&self, extra: Value) -> Value {
        let mut p = self.workspace.clone();
        p["sessionId"] = json!(self.session);
        p["runtimePolicy"] = json!("existing-only");
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json!([p])
    }
    async fn read_loaded(&mut self) -> Result<Value, Error> {
        let loaded = self
            .read_rpc("readSession", json!({"messageLimit":1}))
            .await?;
        if loaded["session"]["sessionId"] != self.session
            || loaded
                .pointer("/session/workspace/workspacePath")
                .is_some_and(|p| p != &self.workspace["workspacePath"])
        {
            return Err(Error::ProtocolError);
        }
        Ok(loaded)
    }
    async fn read_rpc(&mut self, method: &str, extra: Value) -> Result<Value, Error> {
        self.rpc(method, extra).await.map_err(|err| match err {
            Error::OutcomeUnknown => Error::ServerUnavailable,
            other => other,
        })
    }
    async fn rpc(&mut self, method: &str, extra: Value) -> Result<Value, Error> {
        Ok(self
            .conn
            .request(AGENT, method, self.args(extra), LIMIT)
            .await?
            .payload)
    }
    async fn write(&mut self, bytes: Vec<u8>) -> Result<(), Error> {
        timeout(
            LIMIT,
            self.conn
                .socket
                .as_mut()
                .ok_or(Error::ServerUnavailable)?
                .send(Message::Binary(bytes.into())),
        )
        .await
        .map_err(|_| Error::TimedOut)?
        .map_err(|_| Error::ServerUnavailable)
    }
    async fn listener_frame(&mut self, begin: bool) -> Result<(), Error> {
        let header = if begin {
            json!([102, self.listener, AGENT, "onDynamicConversationFrame"])
        } else {
            json!([103, self.listener])
        };
        let mut body = encode_value(&header)?;
        if begin {
            body.extend(encode_value(&self.workspace)?);
        } else {
            body.push(0);
        }
        let mut frame = vec![0; PROTOCOL_HEADER_SIZE];
        frame[0] = 1;
        frame[9..13].copy_from_slice(
            &u32::try_from(body.len())
                .map_err(|_| Error::ProtocolError)?
                .to_be_bytes(),
        );
        frame.extend(body);
        self.write(frame).await
    }
    async fn snapshot(&mut self) -> Result<Snapshot, Error> {
        let (method, extra) = match self.sub.as_ref() {
            None => (
                "subscribeConversationV4",
                json!({"visibility":"background"}),
            ),
            Some(sub) => (
                "resyncConversationV4",
                json!({"subscriptionId":sub,"base":null,"forceSnapshot":true}),
            ),
        };
        let req = self.conn.next_request_id;
        self.conn.next_request_id += 1;
        self.write(encode_request(req, AGENT, method, self.args(extra))?)
            .await?;
        timeout(LIMIT, async {
            let mut early = Vec::new();
            let mut early_bytes = 0;
            let mut ack = false;
            let mut frames = Frames::default();
            let mut snapshot = None;
            loop {
                let message = self
                    .conn
                    .socket
                    .as_mut()
                    .ok_or(Error::ServerUnavailable)?
                    .next()
                    .await
                    .ok_or(Error::ServerUnavailable)?
                    .map_err(|_| Error::ServerUnavailable)?;
                let Message::Binary(bytes) = message else {
                    if matches!(message, Message::Close(_)) {
                        return Err(Error::ServerUnavailable);
                    }
                    continue;
                };
                let (h, p) = decode_frame(&bytes)?;
                let id = h.get(1).and_then(Value::as_u64);
                match h.first().and_then(Value::as_u64) {
                    Some(204) if id == Some(self.listener) && snapshot.is_none() => {
                        if let Some(sub) = &self.sub {
                            snapshot = frames.accept(p, sub, &self.session)?;
                        } else {
                            if p["topic"] != format!("conversation/{}", self.session) {
                                continue;
                            }
                            early_bytes += bytes.len();
                            if early.len() >= 1024 || early_bytes > 2 * MAX_BYTES {
                                return Err(Error::ProtocolError);
                            }
                            early.push(p);
                        }
                    }
                    Some(201) if id == Some(req) => {
                        let sub = match (&self.sub, p.pointer("/ack/subscriptionId")) {
                            (Some(existing), None) => existing.as_str(),
                            (_, Some(id)) => string(id)?,
                            _ => return Err(Error::ProtocolError),
                        }
                        .to_owned();
                        if self.sub.as_deref().is_some_and(|s| s != sub) {
                            return Err(Error::ProtocolError);
                        }
                        self.sub = Some(sub.to_owned());
                        ack = true;
                        for p in early.drain(..) {
                            if let Some(s) = frames.accept(p, &sub, &self.session)? {
                                snapshot = Some(s);
                                break;
                            }
                        }
                    }
                    Some(202 | 203) if id == Some(req) => return Err(Error::ProtocolError),
                    _ => {}
                }
                if ack && let Some(s) = snapshot.take() {
                    return Ok(s);
                }
            }
        })
        .await
        .map_err(|_| Error::TimedOut)?
    }
    async fn close(mut self) {
        let _ = self.listener_frame(false).await;
        if let Some(sub) = self.sub.take() {
            let _ = self
                .rpc("unsubscribeConversationV4", json!({"subscriptionId":sub}))
                .await;
        }
        let _ = self.conn.close().await;
    }
    async fn query(&mut self, command: &str) -> Result<Option<Value>, Error> {
        let key = json!({"sessionId":self.session,"commandId":command});
        let response = self
            .read_rpc("queryConversationCommandsV4", json!({"commands":[key]}))
            .await?;
        let mut matches = response["results"]
            .as_array()
            .ok_or(Error::ProtocolError)?
            .iter()
            .filter(|r| r["key"]["sessionId"] == self.session && r["key"]["commandId"] == command);
        let receipt = &matches.next().ok_or(Error::ProtocolError)?["result"];
        if matches.next().is_some() {
            return Err(Error::ProtocolError);
        }
        if receipt == "unknown" {
            Ok(None)
        } else if receipt["commandId"] == command {
            Ok(Some(receipt.clone()))
        } else {
            Err(Error::ProtocolError)
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum QueueStatus {
    Accepted,
    StaleNoWrite,
    NotSubmitted,
}
#[derive(Debug, Serialize)]
pub struct QueueOutcome {
    pub status: QueueStatus,
    pub state: QueueState,
}

pub struct QueueSubscription {
    transport: Subscription,
    snapshot: Snapshot,
}
impl QueueSubscription {
    pub async fn open(
        instance: ZcodeInstance,
        workspace: &Path,
        session_id: &str,
    ) -> Result<Self, Error> {
        let transport = Subscription::open(instance, workspace, session_id).await?;
        Self::subscribe(transport).await
    }

    async fn subscribe(mut transport: Subscription) -> Result<Self, Error> {
        match transport.snapshot().await {
            Ok(snapshot) => Ok(Self {
                transport,
                snapshot,
            }),
            Err(e) => {
                transport.close().await;
                Err(e)
            }
        }
    }

    pub fn state(&self) -> QueueState {
        self.snapshot.state()
    }
    pub fn log_epoch(&self) -> &str {
        &self.snapshot.log_epoch
    }
    pub async fn can_resume(&mut self) -> Result<bool, Error> {
        if self.snapshot.queue.items.is_empty()
            || !matches!(
                self.snapshot.control.phase.as_str(),
                "completedSuccess" | "completedInterrupted" | "error"
            )
        {
            return Ok(false);
        }
        Ok(can_send(&self.transport.read_loaded().await?))
    }

    pub async fn close(self) {
        self.transport.close().await;
    }

    /// Set recovering only when this intent has a dispatch marker for log_epoch().
    /// The callback must durably mark the intent or verify its existing epoch.
    /// An existing marker for another epoch must reject even at the same revision.
    pub async fn resume(
        &mut self,
        input_id: &str,
        expected_revision: u64,
        allow_send: bool,
        recovering: bool,
        before_send: impl FnOnce(&str) -> Result<(), Error>,
    ) -> Result<QueueOutcome, Error> {
        if input_id.trim().is_empty() || expected_revision > MAX_SAFE {
            return Err(Error::InvalidInstance);
        }
        let ack = if let Some(receipt) = self.transport.query(input_id).await? {
            if !recovering {
                return Ok(QueueOutcome {
                    status: QueueStatus::NotSubmitted,
                    state: self.state(),
                });
            }
            receipt
        } else {
            if !allow_send {
                return Ok(QueueOutcome {
                    status: QueueStatus::NotSubmitted,
                    state: self.state(),
                });
            }
            if self.snapshot.revision != expected_revision {
                return Ok(QueueOutcome {
                    status: QueueStatus::StaleNoWrite,
                    state: self.state(),
                });
            }
            if !self.can_resume().await? {
                return Ok(QueueOutcome {
                    status: QueueStatus::NotSubmitted,
                    state: self.state(),
                });
            }
            let issued = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| Error::ProtocolError)?
                .as_millis() as u64;
            let sub = &mut self.transport;
            let base = &self.snapshot;
            let envelope = json!({"commandId":input_id,"clientId":"agent-herder","sessionId":sub.session,
                "type":"setAutoDrain","payload":{"autoDrain":true},"baseRevision":base.revision,
                "baseLogEpoch":base.log_epoch,"issuedAt":issued});
            before_send(&base.log_epoch).map_err(|err| match err {
                // No native command has been sent when writing the local marker fails.
                Error::OutcomeUnknown => Error::ProtocolError,
                other => other,
            })?;
            match sub
                .rpc("sendConversationCommandV4", json!({"envelope":envelope}))
                .await
            {
                Ok(ack) => ack,
                Err(_) => sub
                    .query(input_id)
                    .await
                    .ok()
                    .flatten()
                    .ok_or(Error::OutcomeUnknown)?,
            }
        };
        if ack["commandId"] != input_id {
            return Err(Error::OutcomeUnknown);
        }
        if !recovering && ack["status"] == "duplicate" {
            return Ok(QueueOutcome {
                status: QueueStatus::NotSubmitted,
                state: self.state(),
            });
        }
        let base = &self.snapshot;
        let fresh = self
            .transport
            .snapshot()
            .await
            .map_err(|_| Error::OutcomeUnknown)?;
        let status = match ack["status"].as_str() {
            Some("stale") => QueueStatus::StaleNoWrite,
            Some("accepted" | "duplicate")
                if fresh.log_epoch == base.log_epoch
                    && fresh.queue.auto_drain
                    && fresh.revision >= base.revision
                    && number(&ack["revisionAtDecision"]).is_ok_and(|r| r <= fresh.revision) =>
            {
                QueueStatus::Accepted
            }
            _ => return Err(Error::OutcomeUnknown),
        };
        self.snapshot = fresh;
        Ok(QueueOutcome {
            status,
            state: self.state(),
        })
    }
}

fn can_send(loaded: &Value) -> bool {
    let runtime = &loaded["runtime"];
    matches!(
        loaded["session"]["status"].as_str(),
        Some("idle" | "completed" | "error" | "paused")
    ) && runtime["pendingRequestIds"]
        .as_array()
        .is_some_and(Vec::is_empty)
        && ["activeTurnId", "activeTurnKind"]
            .iter()
            .all(|k| runtime[k].is_null() || runtime[k] == "")
}

#[cfg(test)]
mod queue_tests {
    use super::super::{InstanceRef, ZcodeConnectionState};
    use super::*;
    use crate::domain::address::NodeRef;
    use tokio::net::{TcpListener, TcpStream};
    use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, accept_async, connect_async};

    fn logical(revision: u64, drained: bool) -> Value {
        json!({"subscriptionId":"sub","topic":"conversation/session","fromSeq":0,"toSeq":revision,
        "payload":{"kind":"snapshot","snapshot":{"seq":revision,"logEpoch":"epoch","revision":revision,
        "sessionId":"session","control":{"phase":"completedSuccess"},"queue":{"autoDrain":drained,
        "items":if drained {json!([])}else{json!([{"queueItemId":"one"}])}}}}})
    }

    #[test]
    fn fragments_require_exact_owner_length_and_crc() {
        let bytes = serde_json::to_vec(&logical(7, false)).unwrap();
        assert_eq!(crc32(b"123456789"), 0xcbf43926);
        let (left, right) = bytes.split_at(bytes.len() / 2);
        let fragment = |index, part: &[u8]| {
            json!({"kind":"fragment","wireVersion":3,"logicalFrameOrdinal":1,
            "logicalFrameId":"frame","subscriptionId":"sub","topic":"conversation/session","fragmentIndex":index,
            "fragmentCount":2,"logicalBytes":bytes.len(),"checksum":{"algorithm":"crc32","value":format!("{:08x}",crc32(&bytes))},
            "dataBase64":STANDARD.encode(part)})
        };
        let mut frames = Frames::default();
        let last = fragment(1, right);
        assert!(
            frames
                .accept(last.clone(), "foreign", "session")
                .unwrap()
                .is_none()
        );
        for _ in 0..2 {
            assert!(
                frames
                    .accept(last.clone(), "sub", "session")
                    .unwrap()
                    .is_none()
            );
        }
        let snapshot = frames
            .accept(fragment(0, left), "sub", "session")
            .unwrap()
            .unwrap();
        assert_eq!(
            snapshot.state().oldest_queue_item_id.as_deref(),
            Some("one")
        );
        for mut f in [fragment(1, right), fragment(0, left)] {
            f["checksum"]["value"] = json!("00000000");
            let complete = f["fragmentIndex"] == 0;
            assert_eq!(frames.accept(f, "sub", "session").is_err(), complete);
        }
    }

    async fn reply(socket: &mut WebSocketStream<TcpStream>, kind: u64, id: u64, payload: Value) {
        let mut body = encode_value(&json!([kind, id])).unwrap();
        body.extend(encode_value(&payload).unwrap());
        let mut bytes = vec![0; 13];
        bytes[0] = 1;
        bytes[9..13].copy_from_slice(&(body.len() as u32).to_be_bytes());
        bytes.extend(body);
        socket.send(Message::Binary(bytes.into())).await.unwrap();
    }

    #[tokio::test]
    async fn queue_wire_cas_and_receipt_after_consumption() {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let fixture = tokio::spawn(async move {
            let mut socket = accept_async(server.accept().await.unwrap().0)
                .await
                .unwrap();
            let mut listener = 0;
            let mut sent = false;
            let mut read_count = 0;
            let mut resync_count = 0;
            let mut methods = vec![];
            let mut disposed = false;
            while let Some(Ok(Message::Binary(bytes))) = socket.next().await {
                let (h, p) = decode_frame(&bytes).unwrap();
                let id = h[1].as_u64().unwrap();
                if h[0] == 102 {
                    assert_eq!(h[3], "onDynamicConversationFrame");
                    assert_eq!(p["workspaceKey"], "/fixture");
                    listener = id;
                    continue;
                }
                if h[0] == 103 {
                    assert_eq!(id, listener);
                    disposed = true;
                    continue;
                }
                let method = h[3].as_str().unwrap();
                methods.push(method.to_owned());
                let args = &p[0];
                assert_eq!(args["sessionId"], "session");
                assert_eq!(args["runtimePolicy"], "existing-only");
                let ack = json!({"commandId":"input","status":"accepted","revisionAtDecision":8});
                let result = match method {
                    "readSession" => {
                        read_count += 1;
                        json!({"session":{"sessionId":"session","status":"idle"},"runtime":{"pendingRequestIds":if matches!(read_count,2|4) {json!(["blocked"])}else{json!([])}}})
                    }
                    "subscribeConversationV4" | "resyncConversationV4" => {
                        if sent {
                            assert_eq!(args["base"], Value::Null);
                            assert_eq!(args["forceSnapshot"], true);
                            resync_count += 1;
                        }
                        let frame = logical(if sent { 8 } else { 7 }, sent && resync_count <= 2);
                        let mut wire = json!({"topic":frame["topic"],"subscriptionId":"sub","kind":"complete","wireVersion":3,"logicalFrameId":"f","logicalFrameOrdinal":1,"frame":frame});
                        wire["subscriptionId"] = json!("foreign");
                        reply(&mut socket, 204, listener, wire.clone()).await;
                        wire["subscriptionId"] = json!("sub");
                        reply(&mut socket, 204, listener, wire).await;
                        if sent {
                            json!({})
                        } else {
                            json!({"ack":{"subscriptionId":"sub"}})
                        }
                    }
                    "queryConversationCommandsV4" => {
                        if args["commands"][0]["commandId"] == "preflight-error" {
                            reply(
                                &mut socket,
                                202,
                                id,
                                json!({"message":"receipt store unavailable"}),
                            )
                            .await;
                            continue;
                        }
                        assert_eq!(
                            args["commands"],
                            json!([{"commandId":"input","sessionId":"session"}])
                        );
                        json!({"results":[{"key":args["commands"][0],"result":if sent {ack} else {json!("unknown")}}]})
                    }
                    "sendConversationCommandV4" => {
                        assert!(!sent);
                        let mut envelope = args["envelope"].clone();
                        assert!(
                            envelope
                                .as_object_mut()
                                .unwrap()
                                .remove("issuedAt")
                                .unwrap()
                                .is_u64()
                        );
                        assert_eq!(
                            envelope,
                            json!({"commandId":"input","clientId":"agent-herder","sessionId":"session","type":"setAutoDrain","baseLogEpoch":"epoch","baseRevision":7,"payload":{"autoDrain":true}})
                        );
                        sent = true;
                        // Command persisted, but the RPC returned an error instead of its receipt.
                        reply(&mut socket, 202, id, json!({"message":"reply unavailable"})).await;
                        continue;
                    }
                    "unsubscribeConversationV4" => {
                        assert!(disposed);
                        assert_eq!(args["subscriptionId"], "sub");
                        json!({})
                    }
                    _ => panic!("{method}"),
                };
                reply(&mut socket, 201, id, result).await;
            }
            methods
        });
        let socket: WebSocketStream<MaybeTlsStream<TcpStream>> =
            connect_async(format!("ws://{addr}")).await.unwrap().0;
        let conn = ZcodeConnection {
            instance: ZcodeInstance::new(
                InstanceRef {
                    node: NodeRef("fixture".into()),
                    instance_id: "fixture".into(),
                },
                "/fixture".into(),
            )
            .unwrap(),
            socket: Some(socket),
            state: ZcodeConnectionState::Connected,
            next_request_id: 1,
        };
        let transport = Subscription::attach(conn, json!({"workspaceKey":"/fixture"}), "session")
            .await
            .unwrap();
        let mut sub = QueueSubscription::subscribe(transport).await.unwrap();
        assert_eq!(sub.state().base_revision, 7);
        assert_eq!(sub.log_epoch(), "epoch");
        assert!(!sub.can_resume().await.unwrap());
        assert!(sub.can_resume().await.unwrap());
        assert!(matches!(
            sub.resume("preflight-error", 7, true, false, |_| panic!(
                "failed query reached dispatch"
            ))
            .await,
            Err(Error::RemoteRpcError(_))
        ));
        for (allow, recovering, rev, status) in [
            (false, false, 7, "not-submitted"),
            (true, false, 6, "stale-no-write"),
            (true, false, 7, "not-submitted"),
            (true, false, 7, "epoch mismatch"),
            (true, false, 7, "accepted"),
            (true, false, 7, "not-submitted"),
            (false, true, 7, "accepted"),
        ] {
            let mut marker_calls = 0;
            let result = sub
                .resume("input", rev, allow, recovering, |epoch| {
                    assert_eq!(epoch, "epoch");
                    marker_calls += 1;
                    if status == "epoch mismatch" {
                        // Parent found a different epoch in the durable record at revision 7.
                        return Err(Error::ProtocolError);
                    }
                    Ok(())
                })
                .await;
            if status == "epoch mismatch" {
                assert_eq!(marker_calls, 1);
                assert!(matches!(result, Err(Error::ProtocolError)));
                continue;
            }
            assert_eq!(
                marker_calls,
                usize::from(status == "accepted" && !recovering)
            );
            let outcome = result.unwrap();
            assert_eq!(serde_json::to_value(outcome.status).unwrap(), status);
            if status == "accepted" {
                assert!(!sub.can_resume().await.unwrap());
                assert!(outcome.state.auto_drain);
                assert_eq!(outcome.state.pending_count, 0);
            }
        }
        assert!(matches!(
            sub.resume("input", 7, false, true, |_| panic!(
                "replay reached dispatch"
            ))
            .await,
            Err(Error::OutcomeUnknown)
        ));
        sub.close().await;
        assert_eq!(
            fixture.await.unwrap(),
            [
                "readSession",
                "subscribeConversationV4",
                "readSession",
                "readSession",
                "queryConversationCommandsV4",
                "queryConversationCommandsV4",
                "queryConversationCommandsV4",
                "queryConversationCommandsV4",
                "readSession",
                "queryConversationCommandsV4",
                "readSession",
                "queryConversationCommandsV4",
                "readSession",
                "sendConversationCommandV4",
                "queryConversationCommandsV4",
                "resyncConversationV4",
                "queryConversationCommandsV4",
                "queryConversationCommandsV4",
                "resyncConversationV4",
                "queryConversationCommandsV4",
                "resyncConversationV4",
                "unsubscribeConversationV4"
            ]
        );
    }

    #[test]
    fn fresh_permission_and_turn_proof_is_required() {
        for runtime in [
            json!({}),
            json!({"pendingRequestIds":["p"]}),
            json!({"pendingRequestIds":[],"activeTurnId":"t"}),
            json!({"pendingRequestIds":[],"activeTurnKind":"user"}),
        ] {
            assert!(!can_send(
                &json!({"session":{"sessionId":"session","status":"idle"},"runtime":runtime}),
            ));
        }
    }
}
