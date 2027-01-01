//! Effects at the edge: the Unix socket meshd forwards herder calls to.
//! Each connection carries one JSON request through EOF and one JSON reply.
use super::{long_call::LongCalls, wire};
use serde_json::Value;
use std::{collections::BTreeSet, future::Future, path::Path, pin::Pin, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
};

pub type Reply = Pin<Box<dyn Future<Output = Result<Value, &'static str>> + Send>>;
pub type Dispatch = Arc<dyn Fn(String, Value) -> Reply + Send + Sync>;

/// mesh-core gives the whole remote call 3 s; leave room for the trip back.
const DISPATCH_DEADLINE: Duration = Duration::from_millis(2_500);

/// Binds a fresh 0600 socket, replacing only a stale socket left at `path`.
pub fn bind(path: &Path) -> std::io::Result<UnixListener> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if !meta.file_type().is_socket() {
            return Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "meshd service path is not a socket"));
        }
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(std::io::Error::new(std::io::ErrorKind::AddrInUse, "meshd service socket is in use"));
        }
        std::fs::remove_file(path)?;
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Serves until the listener fails. Every connection is independent.
pub async fn serve(listener: UnixListener, allowed: BTreeSet<String>, dispatch: Dispatch) {
    if allowed.is_empty() {
        crate::qlog!("[agent-herder] warning: meshd service admits every verified roster member; set AGENT_HERDER_MESHD_ALLOWED_PEERS to narrow it");
    }
    let allowed = Arc::new(allowed);
    let calls = Arc::new(LongCalls::default());
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let (allowed, dispatch, calls) = (allowed.clone(), dispatch.clone(), calls.clone());
        tokio::spawn(async move {
            let _ = handle(stream, &allowed, &dispatch, &calls).await;
        });
    }
}

async fn handle(mut stream: UnixStream, allowed: &BTreeSet<String>, dispatch: &Dispatch, calls: &LongCalls) -> std::io::Result<()> {
    let mut bytes = Vec::new();
    let read = tokio::time::timeout(
        DISPATCH_DEADLINE,
        (&mut stream).take(wire::LIMIT as u64 + 1).read_to_end(&mut bytes),
    )
    .await;
    let outcome = match read {
        Ok(Ok(_)) => answer(&bytes, allowed, dispatch, calls).await,
        _ => Err("invalid_request"),
    };
    stream.write_all(&wire::encode_reply(outcome)).await?;
    stream.shutdown().await
}

async fn answer(bytes: &[u8], allowed: &BTreeSet<String>, dispatch: &Dispatch, calls: &LongCalls) -> Result<Value, &'static str> {
    let inbound = wire::parse_inbound(bytes)?;
    if !wire::admits(&inbound.peer, allowed) {
        return Err("meshd_peer_not_allowed");
    }
    if inbound.tool == wire::PING {
        return Ok(serde_json::json!({"service": wire::SERVICE,"herder":crate::wire_versions::peer_hello()}));
    }
    use crate::wire_versions::{PEER, LEGACY, compatibility};
    let version = inbound.herder.get("protocolVersion").map_or(Some(LEGACY), Value::as_str);
    if inbound.tool != "discover_instances"
        && let Some(code) = compatibility(PEER, version).error("fleet_update_peer", "fleet_update_caller")
    {
        return Err(code);
    }
    calls.answer(&inbound.peer, inbound.tool, inbound.arguments, dispatch, DISPATCH_DEADLINE).await
}
