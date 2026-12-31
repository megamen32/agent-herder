//! Effects at the edge: one HTTP/1.1 exchange per call on the local meshd socket.
use super::{long_call::{self, Failed}, wire::{self, MeshdFailure}};
use serde_json::Value;
use std::{path::PathBuf, sync::atomic::{AtomicU64, Ordering}, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// mesh-core bounds a named call to 3 s; the local exchange gets a little more.
const EXCHANGE_DEADLINE: Duration = Duration::from_millis(3_500);

pub struct MeshdClient {
    socket: PathBuf,
    sequence: AtomicU64,
}

impl MeshdClient {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket, sequence: AtomicU64::new(1) }
    }

    /// The first existing socket among [`wire::socket_candidates`] for this process.
    pub fn from_env() -> Option<Self> {
        let explicit = std::env::var("AGENT_HERDER_MESHD_SOCKET").ok();
        let user = std::env::var("USER").ok();
        let runtime = std::env::var("XDG_RUNTIME_DIR").ok();
        wire::socket_candidates(explicit.as_deref(), user.as_deref(), runtime.as_deref())
            .into_iter()
            .map(PathBuf::from)
            .find(|path| path.exists())
            .map(Self::new)
    }

    pub fn socket(&self) -> &std::path::Path {
        &self.socket
    }

    async fn exchange(&self, request: Vec<u8>) -> Result<(u16, Value), MeshdFailure> {
        let mut stream = tokio::net::UnixStream::connect(&self.socket)
            .await
            .map_err(|_| MeshdFailure::Unavailable)?;
        let work = async {
            stream.write_all(&request).await.map_err(|_| MeshdFailure::Unavailable)?;
            let mut bytes = Vec::new();
            (&mut stream)
                .take(wire::RESPONSE_LIMIT as u64 + 1)
                .read_to_end(&mut bytes)
                .await
                .map_err(|_| MeshdFailure::SendFailed)?;
            if bytes.len() > wire::RESPONSE_LIMIT {
                return Err(MeshdFailure::Invalid);
            }
            wire::parse_http_response(&bytes)
        };
        tokio::time::timeout(EXCHANGE_DEADLINE, work)
            .await
            .map_err(|_| MeshdFailure::SendFailed)?
    }

    /// Endpoint IDs of the other roster members this daemon knows.
    pub async fn peers(&self) -> Result<std::collections::BTreeSet<String>, MeshdFailure> {
        let (status, body) = self.exchange(wire::http_request("GET", "/v1/peers", b"")).await?;
        wire::parse_peers(status, &body)
    }

    /// Calls `tool` on the herder service of the roster member `peer`.
    pub async fn call(&self, peer: &str, tool: &str, arguments: &Value) -> Result<Value, MeshdFailure> {
        if !self.peers().await?.contains(peer) {
            return Err(MeshdFailure::PeerUnknown);
        }
        if !wire::is_read_only(tool) {
            // A write is sent only to a peer whose herder service answers;
            // otherwise the failure is known to precede dispatch.
            match self.send(peer, wire::PING, &serde_json::json!({})).await {
                Ok(_) => {}
                Err(MeshdFailure::Refused(code)) => return Err(MeshdFailure::Refused(code)),
                Err(_) => return Err(MeshdFailure::NoService),
            }
        }
        let started = std::time::Instant::now();
        let mut heard = started;
        loop {
            // The peer keeps a slow read running; the same question collects its answer.
            let asked = std::time::Instant::now();
            let reply = self.send(peer, tool, arguments).await;
            let Err(why) = reply else { return reply };
            if long_call::running(why) {
                heard = std::time::Instant::now();
            }
            let failed = Failed { why, took: asked.elapsed(), elapsed: started.elapsed(), silence: heard.elapsed() };
            if !long_call::ask_again(tool, arguments, failed) {
                return reply;
            }
            tokio::time::sleep(long_call::PAUSE).await;
        }
    }

    async fn send(&self, peer: &str, tool: &str, arguments: &Value) -> Result<Value, MeshdFailure> {
        let nonce = format!(
            "{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0),
            self.sequence.fetch_add(1, Ordering::Relaxed)
        );
        let body = wire::send_body(peer, &wire::task_id(tool, arguments, &nonce), tool, arguments)?;
        let (status, reply) = self.exchange(wire::http_request("POST", "/v1/send", &body)).await?;
        wire::parse_send_reply(status, &reply)
    }
}

impl MeshdClient {
    /// Settings uses the daemon's identity, never the machine's mutable hostname.
    pub async fn local_herder_address(&self) -> Option<String> {
        let (status, body) = self
            .exchange(wire::http_request("GET", "/v1/status", b""))
            .await
            .ok()?;
        super::address::from_status(status, &body)
    }

    /// The verified roster as `(name, node_id)` pairs.
    pub async fn roster(&self) -> Result<Vec<(String, String)>, MeshdFailure> {
        let (status, body) = self.exchange(wire::http_request("GET", "/v1/status", b"")).await?;
        wire::parse_roster(status, &body)
    }

    /// Calls `tool` on the herder service of the node herder knows as `host`.
    pub async fn call_host(&self, host: &str, tool: &str, arguments: &Value) -> Result<Value, MeshdFailure> {
        if wire::is_endpoint_id(host) {
            return self.call(host, tool, arguments).await;
        }
        let peer = wire::resolve_node(host, &self.roster().await?).ok_or(MeshdFailure::PeerUnknown)?;
        self.call(&peer, tool, arguments).await
    }
}
