//! Opt-in, instance-bound Codex AHAP process. No runtime registration.
use super::{
    connection::{CodexInstance, RpcError},
    inventory::open_state,
    read::{CodexReadError, CodexReader},
};
use crate::adapters::{
    ahap_contract::{ItemPage, ObserveTurnResult},
    ahap_dispatch::{Call, Fault, Profile, stdio},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    io::{self, Read},
    path::{Path, PathBuf},
    time::Duration,
};
pub mod cli;
mod history;
mod lifecycle;
use history::*;
#[cfg(test)]
mod tests;

const BAD: Fault = Fault {
    code: -32000,
    message: "Codex read failed or malformed",
    data: None,
};
const INVALID: Fault = Fault {
    code: -32602,
    message: "Invalid Codex history cursor",
    data: None,
};
type Reply = Result<Value, Fault>;
const TIMEOUT: Duration = Duration::from_secs(10);
fn profile(methods: &[&str]) -> Profile<'static> {
    Profile::new("codex", methods)
        .expect("known AHAP methods")
        .with_stop_hook("codex-stop-hook-v1")
        .with_local_manifest().with_launcher_caps(&["stopFence", "stopCheckIdle", "observeHeld", "adoptRunning", "retryBusyWriter", "semanticRecovery", "inventory", "nativeInventory", "reconcileInventory", "settleCompleted", "quickSnapshotOrNative", "fullList", "quickSkipModels", "nativeParent", "coldCapacityRecovery", "coldInterruptedRecovery", "coldBusyQueue"])
        .with_quota_retry_429()
}

impl super::control::CodexControl {
    pub(crate) fn harness_caps(&self) -> crate::domain::harness_caps::HarnessCaps {
        crate::domain::harness_caps::HarnessCaps::from_init(&profile(METHODS).initialize_result())
            .expect("valid built-in AHAP declaration")
    }
}

const METHODS: &[&str] = &[
    "init",
    "sendMessage",
    "sendActiveMessage",
    "getMessageAdmission",
    "getCoordinationMessageAdmission",
    "stopTurn",
    "resumeSession",
    "getSession",
    "listSessions",
    "getSessionMessages",
    "observeTurn",
    "getCodexHistoryPage",
    "listModels",
    "readModelCatalog",
    "createSession",
    "renameSession",
    "archiveSession",
    "getSessionSettings",
    "getPermissionState",
    "setPermissions",
];

pub fn serve(instance: CodexInstance, host: &str) -> io::Result<()> {
    let profile = profile(METHODS);
    let mut reader = None;
    let mut owner = lifecycle::Owner::default();
    stdio::serve(&profile, io::stdin().lock(), io::stdout().lock(), |call| {
        if call.method() == "init" {
            reader = Some(CodexReader::open(instance.clone(), TIMEOUT).map_err(|_| BAD)?);
            return Ok(Value::Null);
        }
        let r = reader.as_mut().ok_or(BAD)?;
        let generation = r.connection.process_id();
        let result = invoke(r, host, call, &mut owner);
        // Catalog and status reads can reopen the native connection.
        if generation != r.connection.process_id() {
            owner = lifecycle::Owner::default();
        }
        result
    })
}

fn invoke(r: &mut CodexReader, host: &str, call: &Call, owner: &mut lifecycle::Owner) -> Reply {
    let p = &call.params;
    let id = p.id.as_deref().unwrap_or_default();
    let limit = p.limit.unwrap_or(12) as usize;
    let log = |r: &CodexReader| rollout(r.connection.code_home(), id);
    match call.method() {
        "listModels" | "readModelCatalog" => {
            let rows = r.observed_models().map_err(|_| BAD)?;
            models(&rows, call.method() == "listModels")
        }
        "listSessions" => {
            let opts = p.options.as_ref().unwrap_or(&Value::Null);
            let mut rows = vec![];
            let mut cursor = Value::Null;
            let mut seen = HashSet::new();
            let deadline = std::time::Instant::now() + TIMEOUT;
            loop {
                let page = r
                    .connection
                    .request(
                        "thread/list",
                        json!({"archived":false,"limit":100,
                    "sortKey":"updated_at","sortDirection":"desc","cursor":cursor,"modelProviders":[]}),
                        deadline.checked_duration_since(std::time::Instant::now()).ok_or(BAD)?,
                    )
                    .map_err(|_| BAD)?;
                rows.extend(sessions(&page, host, &opts["cwd"])?);
                cursor = page["nextCursor"].clone();
                if cursor.is_null() || cursor == "" || rows.len() as u64 >= opts["limit"].as_u64().unwrap_or(u64::MAX) {
                    break;
                }
                if !seen.insert(cursor.as_str().ok_or(BAD)?.to_owned()) {
                    return Err(BAD);
                }
            }
            Ok(Value::Array(rows))
        }
        "getSession" => {
            let observed = r.read_thread_status(id);
            let archive = log(r)?;
            reconcile(observed, archive.as_ref(), host)
        }
        "getSessionMessages" => Ok(log(r)?.map_or(Value::Null, |l| tail(&l.messages, limit.min(50)))),
        "observeTurn" => {
            let observation = r.observe_workflow_turn(
                id,
                p.turn_id.as_deref(),
                p.last_message_id.as_deref(),
            );
            serde_json::to_value(ObserveTurnResult {
                session_id: id.into(),
                turn_id: p.turn_id.clone(),
                observation,
            }).map_err(|_| BAD)
        }
        "getCodexHistoryPage" => {
            let end = match source(p.cursor.as_deref())? {
                Source::Rollout(n) => Some(n),
                Source::Native(cursor) => {
                    let mut args = json!({"threadId":id,"sortDirection":"desc","limit":limit});
                    if let Some(c) = cursor {
                        args["cursor"] = json!(c);
                    }
                    match r.connection.request("thread/items/list", args, TIMEOUT) {
                        Ok(page) => return native(page, cursor),
                        Err(RpcError::Remote { code: Some(-32601), .. }) if cursor.is_none() => None,
                        _ => return Err(BAD),
                    }
                }
            };
            log(r)?.map_or(Ok(Value::Null), |l| events(&l.messages, end, limit))
        }
        _ => lifecycle::run(&mut r.connection, owner, host, call),
    }
}

fn reconcile(observed: Result<Value, CodexReadError>, archive: Option<&Log>, host: &str) -> Reply {
    match observed {
        Ok(t) => session(&t, host, archive),
        Err(CodexReadError::Rpc(RpcError::Remote { message, .. }))
            if ["thread not loaded:", "thread not found", "no rollout found"]
                .iter()
                .any(|prefix| message.starts_with(prefix)) =>
        {
            archive.map_or(Ok(Value::Null), |l| session(&l.metadata, host, archive))
        }
        _ => Err(BAD),
    }
}

fn models(rows: &[crate::application::models::ObservedModel], ids: bool) -> Reply {
    if rows.iter().any(|m| m.id.trim().is_empty()) {
        return Err(BAD);
    }
    if ids {
        return Ok(json!(rows.iter().map(|m| &m.id).collect::<Vec<_>>()));
    }
    let entries: Vec<_> = rows
        .iter()
        .map(|m| json!({"id":m.id,"isDefault":m.is_default}))
        .collect();
    Ok(json!({"source":"live","models":entries}))
}

fn sessions(page: &Value, host: &str, cwd: &Value) -> Result<Vec<Value>, Fault> {
    page["data"]
        .as_array()
        .ok_or(BAD)?
        .iter()
        .filter(|t| t["archived"] != true && (cwd.is_null() || t["cwd"] == *cwd))
        .map(|t| session(t, host, None))
        .collect()
}

fn session(t: &Value, host: &str, log: Option<&Log>) -> Reply {
    let id = t["id"].as_str().filter(|s| !s.trim().is_empty()).ok_or(BAD)?;
    let cwd = t["cwd"].as_str().ok_or(BAD)?;
    let time = &t["updatedAt"];
    let date = if let Some(n) = time.as_i64() {
        if n > 100_000_000_000 {
            chrono::DateTime::from_timestamp_millis(n)
        } else {
            chrono::DateTime::from_timestamp(n, 0)
        }
        .ok_or(BAD)?
    } else {
        time.as_str()
            .ok_or(BAD)?
            .parse::<chrono::DateTime<chrono::Utc>>()
            .map_err(|_| BAD)?
    };
    let s = &t["status"];
    let waiting = s["activeFlags"]
        .as_array()
        .is_some_and(|a| a.iter().any(|x| x == "waitingOnApproval"));
    let status = match s["type"].as_str().or(s.as_str()) {
        Some("active") if waiting => "needs_input",
        Some("active") => "running",
        Some("systemError") => "error",
        Some("stopped") => "stopped",
        Some("idle" | "notLoaded") | None => "idle",
        _ => return Err(BAD),
    };
    let title = t["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or(t["preview"].as_str())
        .unwrap_or(id);
    let mut out = json!({"id":id,"harness":"codex","hostId":host,"cwd":cwd,"title":title,"status":status,
        "needsPermission":waiting,"lastActivity":date.to_rfc3339(),"meta":{}});
    if t["model"].is_string() {
        out["model"] = t["model"].clone();
    }
    if let Some(l) = log {
        out["meta"]["sessionFilePath"] = json!(l.path);
        if !l.stop.is_null() {
            out["meta"]["automationStop"] = l.stop.clone();
        }
    }
    Ok(out)
}

/// Native projected events with preserved call identity, including edit receipts.
pub(crate) fn projected_rollout(home: &Path, id: &str) -> Option<Vec<Value>> {
    rollout(home, id).ok().flatten().map(|log| log.messages)
}

// Re-resolve the exact ID for each read: an archive move invalidates the old path.
fn rollout(home: &Path, id: &str) -> Result<Option<Log>, Fault> {
    use rusqlite::OptionalExtension;
    let db = match open_state(home) {
        Ok(db) => db,
        Err(e) if e == "inventory_store_unavailable" => return Ok(None),
        _ => return Err(BAD),
    };
    let path: Option<String> = db
        .query_row("SELECT rollout_path FROM threads WHERE id=?1", [id], |row| row.get(0))
        .optional()
        .map_err(|_| BAD)?;
    let Some(path) = path.map(PathBuf::from) else {
        return Ok(None);
    };
    let path = match path.canonicalize() {
        Ok(p) => p,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(BAD),
    };
    let root = home.canonicalize().map_err(|_| BAD)?;
    if !["sessions", "archived_sessions", "archived_threads"]
        .iter()
        .any(|dir| path.starts_with(root.join(dir)))
    {
        return Err(BAD);
    }
    let mut data = String::new();
    const CAP: u64 = 64 * 1024 * 1024;
    std::fs::File::open(&path)
        .map_err(|_| BAD)?
        .take(CAP + 1)
        .read_to_string(&mut data)
        .map_err(|_| BAD)?;
    if data.len() as u64 > CAP {
        return Err(BAD);
    }
    let (header, body) = data.split_once('\n').unwrap_or((&data, ""));
    let meta: Value = serde_json::from_str(header).map_err(|_| BAD)?;
    if meta["type"] != "session_meta" || meta["payload"]["id"] != id {
        return Err(BAD);
    }
    let metadata = json!({"id":id,"cwd":meta["payload"]["cwd"],"updatedAt":meta["timestamp"],"status":"stopped"});
    Ok(Some(Log {
        path,
        metadata,
        ..project(body)?
    }))
}
