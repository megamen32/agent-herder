use super::*;
use super::tests_more::*;
use crate::{
    adapters::opencode::connection::OpenCodeConnection,
    config::Profile,
    domain::address::{InstanceRef, NodeRef},
};
use std::sync::{Arc, Mutex};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
};

#[derive(Clone, Copy)]
pub(super) enum Ack {
    Lost,
    Conflicting,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Projection {
    Pending,
    ForeignNotFound,
    PromoteOnInboxRead,
    Delivered,
}

pub(super) struct RecoveryWire {
    directory: String,
    ack: Ack,
    projection: Projection,
    submitted: Option<Value>,
    requests: Vec<(String, String)>,
}

impl RecoveryWire {
    fn respond(&mut self, method: &str, path: &str, body: Value) -> Option<(u16, Value)> {
        self.requests.push((method.to_owned(), path.to_owned()));
        if path == "/openapi.json" {
            return Some((
                200,
                json!({"openapi":"3.1.0","paths":{
                    "/api/session":{"get":{},"post":{}},"/api/event":{"get":{}}
                }}),
            ));
        }
        if path == "/api/session/active" {
            return Some((200, json!({"data":{}})));
        }
        let base = session_path(SESSION);
        let payload = match (method, path.strip_prefix(&base)) {
            ("GET", Some("")) => {
                let mut session = session_wire(None, None);
                session["location"]["directory"] = self.directory.clone().into();
                session
            }
            ("GET", Some("/form" | "/permission")) => json!([]),
            ("GET", Some(suffix)) if suffix.starts_with("/message?") => json!([input()]),
            ("GET", Some("/inbox")) => match self.projection {
                Projection::PromoteOnInboxRead => {
                    self.projection = Projection::Delivered;
                    json!([])
                }
                Projection::Delivered => json!([]),
                _ => self
                    .submitted
                    .as_ref()
                    .map_or(json!([]), |row| json!([row])),
            },
            ("GET", Some(suffix)) if suffix == format!("/message/{ID}") => {
                if let Some(row) = self.submitted.as_ref()
                    && self.projection == Projection::Delivered
                {
                    json!({"type":"synthetic","id":row["id"],"time":row["time"],
                        "text":row["payload"]["text"],"description":row["payload"]["description"],
                        "metadata":row["payload"]["metadata"]})
                } else {
                    let session = if self.projection == Projection::ForeignNotFound {
                        "ses_Foreign"
                    } else {
                        SESSION
                    };
                    return Some((
                        404,
                        json!({"_tag":"MessageNotFoundError",
                        "sessionID":session,"messageID":ID}),
                    ));
                }
            }
            ("POST", Some("/synthetic")) => {
                assert_eq!(body["resume"], true);
                let row = json!({
                    "id":body["id"],"sessionID":SESSION,"time":{"created":1600},
                    "type":"synthetic","delivery":body["delivery"],
                    "payload":{"text":body["text"],"description":body["description"],
                        "metadata":body["metadata"]}
                });
                assert!(
                    self.submitted.replace(row.clone()).is_none(),
                    "synthetic was replayed"
                );
                match self.ack {
                    Ack::Lost => return None,
                    Ack::Conflicting => {
                        let mut conflicting = row;
                        conflicting["payload"]["text"] = json!("different input");
                        conflicting
                    }
                }
            }
            _ => panic!("unexpected recovery fixture request {method} {path}"),
        };
        Some((200, json!({"data":payload})))
    }
}

async fn serve_recovery_wire(stream: TcpStream, state: &Mutex<RecoveryWire>) {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();
    stream.read_line(&mut line).await.unwrap();
    let mut request = line.split_whitespace();
    let (method, path) = (request.next().unwrap(), request.next().unwrap());
    let mut length = 0;
    loop {
        let mut header = String::new();
        stream.read_line(&mut header).await.unwrap();
        if header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    stream.read_exact(&mut body).await.unwrap();
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body).unwrap()
    };
    let reply = state.lock().unwrap().respond(method, path, body);
    if let Some((status, reply)) = reply {
        let reply = reply.to_string();
        let response = format!(
            "HTTP/1.1 {status} Fixture\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
            reply.len()
        );
        stream
            .into_inner()
            .write_all(response.as_bytes())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn unknown_synthetic_ack_is_reconciled_by_exact_reads_without_replay() {
    for ack in [Ack::Lost, Ack::Conflicting] {
        let directory = tempfile::TempDir::new().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(RecoveryWire {
            directory: "/tmp/recovery-fixture".into(),
            ack,
            projection: Projection::Pending,
            submitted: None,
            requests: Vec::new(),
        }));
        let server_state = state.clone();
        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                serve_recovery_wire(stream, &server_state).await;
            }
        });
        let target = SessionAddress {
            instance: InstanceRef {
                node: NodeRef("loopback".into()),
                instance_id: "open-code-test".into(),
            },
            native_session_id: SESSION.into(),
        };
        let connection = OpenCodeConnection::open(
            target.instance.clone(),
            &Profile {
                endpoint: Some(endpoint),
                runtime_cwd: directory.path().to_path_buf(),
                worktree_root: directory.path().to_path_buf(),
                secret_ref: None,
            },
            None,
        )
        .await
        .unwrap();
        let control = OpenCodeSessionControl::new(connection);
        let key = RequestKey(KEY.into());
        assert_eq!(
            control
                .recover_recovery_admission(&target, &key)
                .await
                .unwrap(),
            None
        );

        let boundary = control
            .read_recovery_boundary(&target)
            .await
            .unwrap()
            .unwrap();
        let route = RecoveryRoute {
            provider: boundary.provider.clone(),
            model: boundary.model.clone(),
        };
        let permit = RecoveryPermit {
            reserve: 50,
            quota_proof: None,
            still_allowed: &|| true,
        };
        assert!(matches!(
            control
                .submit_recovery(&target, &boundary, &route, permit, "fixture", &key)
                .await,
            Err(SubmitError::OutcomeUnknown { receipt: None, .. })
        ));
        let exact = format!("{}/message/{ID}", session_path(SESSION));
        let inbox = format!("{}/inbox", session_path(SESSION));
        let query = |path: &str| ("GET".to_owned(), path.to_owned());

        let read_start = {
            let mut wire = state.lock().unwrap();
            wire.projection = Projection::ForeignNotFound;
            wire.requests.len()
        };
        assert!(
            control
                .recover_recovery_admission(&target, &key)
                .await
                .is_err()
        );
        assert_eq!(
            state.lock().unwrap().requests[read_start..],
            [query(&exact)]
        );

        state.lock().unwrap().projection = Projection::Pending;
        let receipt = native_receipt(&target, ID.into());
        assert_eq!(
            control
                .recover_recovery_admission(&target, &key)
                .await
                .unwrap(),
            Some(receipt.clone())
        );
        assert!(!control.reconcile_recovery_receipt(&receipt).await.unwrap());

        let read_start = {
            let mut wire = state.lock().unwrap();
            wire.projection = Projection::PromoteOnInboxRead;
            wire.requests.len()
        };
        assert_eq!(
            control
                .recover_recovery_admission(&target, &key)
                .await
                .unwrap(),
            Some(receipt.clone())
        );
        assert_eq!(
            state.lock().unwrap().requests[read_start..],
            [query(&exact), query(&inbox), query(&exact)]
        );
        assert!(control.reconcile_recovery_receipt(&receipt).await.unwrap());
        let writes: Vec<_> = state
            .lock()
            .unwrap()
            .requests
            .iter()
            .filter(|(method, _)| method != "GET")
            .cloned()
            .collect();
        assert_eq!(
            writes,
            [(
                "POST".into(),
                format!("{}/synthetic", session_path(SESSION))
            )]
        );
        server.abort();
        let _ = server.await;
    }
}
