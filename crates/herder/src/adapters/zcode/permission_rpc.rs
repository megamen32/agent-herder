//! ZCode permission edge for the AHAP observer. Each entry point resolves the
//! workspace from the read-only index, performs the native RPCs on one
//! connection, and hands every decision to `permissions`. Writes are sent once
//! and never replayed; an ambiguous outcome is reported as unknown.
use super::archive::{self, Target};
use super::connection::{ZcodeConnection, ZcodeConnectionError, ZcodeInstance};
use super::permissions::{self as perm, failure_reply, refusal};
use crate::adapters::ahap_contract::PermissionResponse;
use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};

const IO: Duration = Duration::from_secs(5);
const TASK: &str = "zcode-task";
const AGENT: &str = "zcode-agent";

fn target(tasks: &Path, native: &Path, id: &str) -> Option<Target> {
    archive::locate(tasks, native, id).ok()
}

/// The native `readSession` read used for every permission decision.
async fn read_snapshot(
    conn: &mut ZcodeConnection,
    t: &Target,
    id: &str,
) -> Result<Value, ZcodeConnectionError> {
    let mut args = archive::workspace(t);
    args["runtimePolicy"] = json!("existing-only");
    args["sessionId"] = json!(id);
    args["messageLimit"] = json!(1);
    Ok(conn
        .request(AGENT, "readSession", json!([args]), IO)
        .await?
        .payload)
}

/// Observed permission state. Any failure reads as null (fail open).
pub async fn state(instance: ZcodeInstance, tasks: &Path, native: &Path, id: &str) -> Value {
    let Some(t) = target(tasks, native, id) else {
        return Value::Null;
    };
    let host = instance.reference.node.0.clone();
    let Ok(mut conn) = ZcodeConnection::open(instance).await else {
        return Value::Null;
    };
    let snapshot = read_snapshot(&mut conn, &t, id).await;
    let _ = conn.close().await;
    let observed = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    snapshot
        .ok()
        .and_then(|s| perm::permission_state(&s, id, &host, &observed))
        .unwrap_or(Value::Null)
}

/// One respond call. The native `zcode-task` RPC is sent once.
pub async fn respond(
    instance: ZcodeInstance,
    tasks: &Path,
    native: &Path,
    id: &str,
    permission_id: &str,
    response: PermissionResponse,
    remember: bool,
) -> Value {
    let Some(t) = target(tasks, native, id) else {
        return refusal(perm::TARGET);
    };
    let mut params = archive::params_for(&t, id);
    params["requestId"] = json!(permission_id);
    params["optionId"] = json!(perm::option_id(
        response == PermissionResponse::Deny,
        remember
    ));
    let Ok(mut conn) = ZcodeConnection::open(instance).await else {
        return failure_reply(&ZcodeConnectionError::ServerUnavailable);
    };
    let rpc = conn
        .request(TASK, "respondPermission", json!([params]), IO)
        .await
        .map(|r| r.payload);
    let _ = conn.close().await;
    perm::respond_reply(&rpc)
}

/// Mode change: validate before any I/O, read, set, then confirm by readback.
pub async fn set_permissions(
    instance: ZcodeInstance,
    tasks: &Path,
    native: &Path,
    id: &str,
    options: &Value,
) -> Value {
    let mode = match perm::native_mode(options) {
        Ok(mode) => mode,
        Err(message) => return refusal(&message),
    };
    let Some(t) = target(tasks, native, id) else {
        return refusal(perm::TARGET);
    };
    let Ok(mut conn) = ZcodeConnection::open(instance).await else {
        return failure_reply(&ZcodeConnectionError::ServerUnavailable);
    };
    let reply = change_mode(&mut conn, &t, id, mode).await;
    let _ = conn.close().await;
    reply
}

async fn change_mode(conn: &mut ZcodeConnection, t: &Target, id: &str, mode: &str) -> Value {
    let before = match read_snapshot(conn, t, id).await {
        Ok(snapshot) => snapshot,
        Err(error) => return failure_reply(&error),
    };
    if let Err(message) = perm::mode_guard(&before, id) {
        return refusal(message);
    }
    let mut args = archive::workspace(t);
    args["sessionId"] = json!(id);
    args["mode"] = json!(mode);
    let ack = match conn.request(AGENT, "setMode", json!([args]), IO).await {
        Ok(response) => response.payload,
        Err(error) => return failure_reply(&error),
    };
    if !perm::mode_confirmed(&ack, id, mode) {
        return refusal(perm::NOT_CONFIRMED);
    }
    match read_snapshot(conn, t, id).await {
        Ok(after) if perm::mode_confirmed(&after, id, mode) => json!({"ok": true}),
        Ok(_) => refusal(perm::READBACK),
        Err(error) => failure_reply(&error),
    }
}
