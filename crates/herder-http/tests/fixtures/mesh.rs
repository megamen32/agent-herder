//! A stand-in for the meshd daemons of two machines: it forwards one named call
//! to the peer's service socket within mesh-core's 3 s, exactly one JSON each way.
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

async fn request(stream: &mut UnixStream) -> (String, Value) {
    let mut bytes = Vec::new();
    loop {
        let mut chunk = [0; 4096];
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        bytes.extend_from_slice(&chunk[..n]);
        let text = String::from_utf8_lossy(&bytes).into_owned();
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|l| l.strip_prefix("Content-Length: ")?.parse::<usize>().ok())
                .unwrap_or(0);
            if body.len() >= length {
                let path = head.split(' ').nth(1).unwrap_or("").to_owned();
                return (path, serde_json::from_str(body).unwrap_or(Value::Null));
            }
        }
        if n == 0 {
            return (String::new(), Value::Null);
        }
    }
}

async fn forward(service: &Path, own: &str, sent: &Value) -> Option<Vec<u8>> {
    let mut peer = UnixStream::connect(service).await.ok()?;
    let call = json!({"peer":own,"task_id":sent["task_id"],"body":sent["body"]});
    peer.write_all(call.to_string().as_bytes()).await.ok()?;
    peer.shutdown().await.ok()?;
    let mut reply = Vec::new();
    peer.read_to_end(&mut reply).await.ok()?;
    (!reply.is_empty()).then_some(reply)
}

/// The daemon of the machine `own`; `others` are `(roster key, service socket)`.
/// A peer whose service is absent answers 502, a slow one 504.
pub fn daemon(core: &Path, own: String, others: Vec<(String, PathBuf)>) {
    let listener = UnixListener::bind(core).unwrap();
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let (own, others) = (own.clone(), others.clone());
            tokio::spawn(async move {
                let (path, sent) = request(&mut stream).await;
                let (status, body) = match path.as_str() {
                    "/v1/peers" => {
                        let keys: Vec<_> = others.iter().map(|(key, _)| key).collect();
                        (200, json!({"peers":keys}).to_string().into_bytes())
                    }
                    "/v1/send" => {
                        let service = others.iter().find(|(key, _)| sent["peer"] == **key);
                        let reply = async { forward(&service?.1, &own, &sent).await };
                        match tokio::time::timeout(Duration::from_secs(3), reply).await {
                            Ok(Some(reply)) => (200, reply),
                            Ok(None) => (502, b"{}".to_vec()),
                            Err(_) => (504, b"{}".to_vec()),
                        }
                    }
                    _ => (404, b"{}".to_vec()),
                };
                let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n", body.len());
                let _ = stream.write_all(&[head.as_bytes(), &body].concat()).await;
                let _ = stream.shutdown().await;
            });
        }
    });
}
