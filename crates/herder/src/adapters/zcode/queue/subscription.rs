use super::*;
use crate::adapters::zcode::directory::names;
pub(super) struct Subscription {
    pub(super) conn: ZcodeConnection,
    pub(super) workspace: Value,
    pub(super) session: String,
    pub(super) listener: u64,
    pub(super) sub: Option<String>,
}
/// Workspace keys of one session. The path must be absolute and the session id non-blank.
fn workspace_of(path: &Path, session: &str) -> Result<Value, Error> {
    let path = path
        .to_str()
        .filter(|_| path.is_absolute())
        .ok_or(Error::InvalidInstance)?;
    if session.trim().is_empty() {
        return Err(Error::InvalidInstance);
    }
    Ok(json!({"workspacePath":path,"workspaceKey":path,"workspaceIdentity":path}))
}

impl Subscription {
    pub(super) async fn open(
        instance: ZcodeInstance,
        path: &Path,
        session: &str,
    ) -> Result<Self, Error> {
        let workspace = workspace_of(path, session)?;
        let conn = ZcodeConnection::open(instance).await?;
        Self::attach(conn, workspace, session)
            .await
            .map_err(|(_, error)| error)
    }
    /// Cold preparation: the same subscription without the loaded-runtime read that `open`
    /// requires. Subscribing is the lifecycle boundary that may restore a cold session, so
    /// a read that needs a loaded runtime would refuse exactly the sessions to restore.
    pub(super) async fn open_cold(
        instance: ZcodeInstance,
        path: &Path,
        session: &str,
    ) -> Result<Self, Error> {
        let workspace = workspace_of(path, session)?;
        let conn = ZcodeConnection::open(instance).await?;
        let mut me = Self::unread(conn, workspace, session);
        me.listener_frame(true).await?;
        Ok(me)
    }
    /// Attaches to a live session. A refusal returns the connection with the error: the attach
    /// only reads the loaded session and registers a listener, so no native command was sent
    /// and the caller may keep the connection's authority (an owned draft).
    pub(super) async fn attach(
        conn: ZcodeConnection,
        workspace: Value,
        session: &str,
    ) -> Result<Self, (ZcodeConnection, Error)> {
        let mut me = Self::unread(conn, workspace, session);
        if let Err(error) = me.read_loaded().await {
            return Err((me.conn, error));
        }
        if let Err(error) = me.listener_frame(true).await {
            return Err((me.conn, error));
        }
        Ok(me)
    }
    fn unread(mut conn: ZcodeConnection, workspace: Value, session: &str) -> Self {
        let listener = conn.next_request_id;
        conn.next_request_id += 1;
        Self {
            conn,
            workspace,
            session: session.into(),
            listener,
            sub: None,
        }
    }
    pub(super) fn args(&self, extra: Value) -> Value {
        let mut p = self.workspace.clone();
        p["sessionId"] = json!(self.session);
        p["runtimePolicy"] = json!("existing-only");
        p.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        json!([p])
    }
    pub(super) async fn read_loaded(&mut self) -> Result<Value, Error> {
        let loaded = self
            .read_rpc("readSession", json!({"messageLimit":1}))
            .await?;
        if loaded["session"]["sessionId"] != self.session
            || loaded
                .pointer("/session/workspace/workspacePath")
                .is_some_and(|p| !names(p, self.workspace["workspacePath"].as_str().unwrap_or_default()))
        {
            return Err(Error::ProtocolError);
        }
        Ok(loaded)
    }
    pub(super) async fn read_rpc(&mut self, method: &str, extra: Value) -> Result<Value, Error> {
        self.rpc(method, extra).await.map_err(|err| match err {
            Error::OutcomeUnknown => Error::ServerUnavailable,
            other => other,
        })
    }
    pub(super) async fn rpc(&mut self, method: &str, extra: Value) -> Result<Value, Error> {
        Ok(self
            .conn
            .request(AGENT, method, self.args(extra), LIMIT)
            .await?
            .payload)
    }
    pub(super) async fn write(&mut self, bytes: Vec<u8>) -> Result<(), Error> {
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
    pub(super) async fn listener_frame(&mut self, begin: bool) -> Result<(), Error> {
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
    pub(super) async fn snapshot(&mut self) -> Result<Snapshot, Error> {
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
    /// Unsubscribe an explicitly refused draft without closing its original create connection.
    /// A failed teardown leaves no reusable connection.
    pub(super) async fn detach(mut self) -> Result<ZcodeConnection, Error> {
        let result = async {
            self.listener_frame(false).await?;
            let sub = self.sub.take().ok_or(Error::ProtocolError)?;
            let ack = self
                .rpc("unsubscribeConversationV4", json!({"subscriptionId":sub}))
                .await?;
            if ack != json!({}) {
                return Err(Error::ProtocolError);
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => Ok(self.conn),
            Err(error) => {
                let _ = self.conn.close().await;
                Err(error)
            }
        }
    }

    pub(super) async fn close(mut self) {
        let _ = self.listener_frame(false).await;
        if let Some(sub) = self.sub.take() {
            let _ = self
                .rpc("unsubscribeConversationV4", json!({"subscriptionId":sub}))
                .await;
        }
        let _ = self.conn.close().await;
    }
    pub(super) async fn query(&mut self, command: &str) -> Result<Option<Value>, Error> {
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

#[cfg(test)]
mod workspace_tests {
    use super::*;

    #[test]
    fn workspace_needs_an_absolute_path_and_a_session_id() {
        let ok = workspace_of(Path::new("/repo"), "s1").expect("absolute workspace");
        assert_eq!(
            ok,
            json!({"workspacePath":"/repo","workspaceKey":"/repo","workspaceIdentity":"/repo"})
        );
        assert!(matches!(
            workspace_of(Path::new("repo"), "s1"),
            Err(Error::InvalidInstance)
        ));
        assert!(matches!(
            workspace_of(Path::new("/repo"), "  "),
            Err(Error::InvalidInstance)
        ));
    }
}
