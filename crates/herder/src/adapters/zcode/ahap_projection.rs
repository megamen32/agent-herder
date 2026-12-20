//! Opt-in ZCode observer. No workspace initialization, cold load or queue mutation.
use super::archive;
use super::cold_continuation::{self, Continuation, Probe, Step};
use super::cold_read::{self, ColdQueue};
use super::connection::{ZcodeConnection, ZcodeInstance, workspace::observe_instance};
use super::message_view::{message_views, resolve_message_limit, session_entry};
use super::native_api;
use super::native_transcript::{self, Failure};
use super::native_transcript_db;
use super::official_overlay;
use super::official_running_edge;
use super::permission_rpc;
use super::raw_transcript;
use super::read::ZcodeSessionReader;
use crate::adapters::ahap_contract::{AgentSession, AgentStatus, Project};
use crate::adapters::ahap_dispatch::{Call, Fault, Profile, stdio};
use crate::domain::address::SessionAddress;
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

#[cfg(test)]
mod tests;

const METHODS: &[&str] = &[
    "init",
    "listSessions",
    "getSession",
    "listActiveSessions",
    "listProjects",
    "archiveSession",
    "getSessionMessages",
    "getRawTranscript",
    "getPermissionState",
    "respondPermission",
    "setPermissions",
];
const BAD: Fault = Fault {
    code: -32000,
    message: "Invalid or unavailable ZCode observation",
    data: None,
};
type Reply = Result<Value, Fault>;

/// The cold read is advertised only with its wired source; otherwise the
/// method is absent and the continuation capability reports unsupported.
fn profile(cold: bool) -> Profile<'static> {
    let mut methods = METHODS.to_vec();
    if cold {
        methods.push("getQueuedContinuationState");
    }
    Profile::new("zcode", &methods)
        .expect("known AHAP methods")
        .with_launcher_caps(&[
            "quickSnapshot",
            "quickDirectFirst",
            "noSessionConvert",
            "coldTransportRecovery",
            "stopFence",
            "stopCheckIdle",
            "observeHeld",
            "resumeLoaded",
            "fleetBypass",
            "semanticRecovery",
            "quotaFallback",
            "inventory",
            "nativeInventory",
            "reconcileInventory",
        ])
        .with_native_continuation(cold_continuation::native_continuation(cold))
}

fn status(
    raw: &str,
    task: i64,
    native: i64,
    mark: Option<(AgentStatus, i64)>,
    tail: i64,
    now: i64,
    window: i64,
) -> AgentStatus {
    use AgentStatus::*;
    let raw = raw.to_ascii_lowercase();
    match raw.as_str() {
        "error" => return Error,
        "waiting" | "needs_input" => return NeedsInput,
        _ => {}
    }
    let recent = |at: i64| at > 0 && now.saturating_sub(at) < window;
    if !matches!(
        raw.as_str(),
        "completed" | "aborted" | "cancelled" | "canceled" | "stopped"
    ) && tail > mark.map_or(0, |m| m.1)
        && tail <= now
        && recent(tail)
    {
        return Running;
    }
    if let Some((state, at)) = mark
        && at.saturating_add(1000) >= native
        && (matches!(state, Idle | Stopped) || state == Running && recent(at))
    {
        return state;
    }
    if raw == "completed" {
        Stopped
    } else if recent(task.max(native)) {
        Running
    } else {
        Idle
    }
}

fn projects(tree: &Value) -> Reply {
    let rows = tree["projects"]
        .as_array()
        .ok_or(BAD)?
        .iter()
        .map(|p| {
            let text = |key| {
                p.pointer(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|v| !v.is_empty())
            };
            let id = text("/id").ok_or(BAD)?;
            let name = ["/name", "/title", "/roots/0/rootPath"]
                .into_iter()
                .find_map(text)
                .unwrap_or(id);
            Ok(Project {
                id: id.into(),
                name: name.into(),
                chat_count: None,
                archived: None,
            })
        })
        .collect::<Result<Vec<_>, Fault>>()?;
    Ok(json!(rows))
}

fn active(mut row: AgentSession, obs: &Value) -> Result<Option<AgentSession>, Fault> {
    if obs["available"] != true || obs["sessionId"] != row.id {
        return Err(BAD);
    }
    let pending = obs["pendingRequestCount"].as_u64().ok_or(BAD)? > 0;
    let turn = obs["activeTurnId"]
        .as_str()
        .filter(|s| !s.trim().is_empty());
    if !pending && turn.is_none() {
        return Ok(None);
    }
    let expiry = DateTime::parse_from_rfc3339(obs["observedAt"].as_str().ok_or(BAD)?)
        .map_err(|_| BAD)?
        .checked_add_signed(chrono::Duration::seconds(15))
        .ok_or(BAD)?;
    row.status = if pending {
        AgentStatus::NeedsInput
    } else {
        AgentStatus::Running
    };
    row.needs_permission = pending;
    let meta = row.meta.get_or_insert_default();
    meta.insert(
        "activityEvidence".into(),
        json!("zcode-existing-native-runtime"),
    );
    meta.insert("activityObservedAt".into(), obs["observedAt"].clone());
    meta.insert(
        "activityExpiresAt".into(),
        json!(expiry.to_rfc3339_opts(SecondsFormat::Millis, true)),
    );
    meta.insert("nativeEventSeq".into(), obs["eventSeq"].clone());
    meta.insert("nativeStateRevision".into(), obs["stateRevision"].clone());
    if let Some(id) = turn {
        meta.insert("activeTurnId".into(), json!(id));
    }
    Ok(Some(row))
}

pub struct Observer {
    pub instance: ZcodeInstance,
    pub tasks: PathBuf,
    pub native: PathBuf,
    pub window_ms: i64,
    pub cold_queue: Option<ColdQueue>,
}

fn last_turn(db: &Connection, id: &str) -> Result<Option<Value>, Fault> {
    let Ok(mut query) = db.prepare_cached(
        "select * from turn_usage where session_id=?
        order by started_at desc,completed_at desc,turn_id desc limit 1",
    ) else {
        return Ok(None);
    };
    let latest = db
        .query_row(
            "select max(time_created) from session_input where session_id=?",
            [id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .unwrap_or_default();
    let mut rows = query.query([id]).map_err(|_| BAD)?;
    let Some(row) = rows.next().map_err(|_| BAD)? else {
        return Ok(None);
    };
    Ok(summary(
        latest,
        |key| row.get::<_, i64>(key).ok(),
        |key| row.get::<_, String>(key).ok(),
    ))
}

fn summary(
    latest: Option<i64>,
    number: impl Fn(&str) -> Option<i64>,
    text: impl Fn(&str) -> Option<String>,
) -> Option<Value> {
    let boundary = number("started_at").max(number("completed_at"));
    if latest.unwrap_or_default() > boundary.unwrap_or_default() {
        return None;
    }
    let mut turn = json!({});
    for (column, key) in [
        ("turn_id", "turnId"),
        ("status", "status"),
        ("user_message_id", "userMessageId"),
        ("error_type", "errorType"),
        ("error_code", "errorCode"),
        ("model_error_type", "modelErrorType"),
        ("error_message", "errorMessage"),
    ] {
        if let Some(value) = text(column)
            && !value.is_empty()
        {
            turn[key] = json!(value);
        }
    }
    for (column, key) in [
        ("started_at", "startedAt"),
        ("completed_at", "completedAt"),
        ("first_model_start_at", "firstModelStartAt"),
        ("first_token_at", "firstTokenAt"),
        ("duration_ms", "durationMs"),
        ("tool_call_count", "toolCallCount"),
    ] {
        if let Some(value) = number(column).filter(|v| *v > 0) {
            turn[key] = json!(value);
        }
    }
    for (column, key) in [
        ("retryable", "retryable"),
        ("cancelled_by_user", "cancelledByUser"),
        ("context_exceeded", "contextExceeded"),
    ] {
        if let Some(value @ (0 | 1)) = number(column) {
            turn[key] = json!(value == 1);
        }
    }
    Some(turn)
}

impl Observer {
    pub fn serve(&self, lifecycle: impl Fn(&str) -> Option<(AgentStatus, i64)>) -> io::Result<()> {
        let profile = profile(self.cold_queue.is_some());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        stdio::serve(&profile, io::stdin().lock(), io::stdout().lock(), |call| {
            rt.block_on(permission_rpc::bounded(
                call.method(),
                self.invoke(call, &lifecycle),
                BAD,
            ))
        })
    }

    async fn invoke(
        &self,
        call: &Call,
        lifecycle: &impl Fn(&str) -> Option<(AgentStatus, i64)>,
    ) -> Reply {
        match call.method() {
            "init"
                if self.window_ms <= 0
                    || !self.tasks.is_absolute()
                    || !self.native.is_absolute() =>
            {
                return Err(BAD);
            }
            "init" => return Ok(Value::Null),
            "listProjects" => {
                let mut conn = ZcodeConnection::open(self.instance.clone())
                    .await
                    .map_err(|_| BAD)?;
                let result = conn
                    .request("project", "readTree", json!([]), Duration::from_secs(5))
                    .await;
                let _ = conn.close().await;
                return projects(&result.map_err(|_| BAD)?.payload);
            }
            "archiveSession" => {
                return archive::archive(
                    self.instance.clone(),
                    &self.tasks,
                    &self.native,
                    call.params.id.as_deref(),
                )
                .await;
            }
            "getPermissionState" => {
                let id = call.params.id.as_deref().ok_or(BAD)?;
                return Ok(permission_rpc::state(
                    self.instance.clone(),
                    &self.tasks,
                    &self.native,
                    id,
                )
                .await);
            }
            "respondPermission" => {
                let p = &call.params;
                let (Some(id), Some(request), Some(response)) =
                    (p.id.as_deref(), p.permission_id.as_deref(), p.response)
                else {
                    return Err(BAD);
                };
                return Ok(permission_rpc::respond(
                    self.instance.clone(),
                    &self.tasks,
                    &self.native,
                    id,
                    request,
                    response,
                    p.remember.unwrap_or(false),
                )
                .await);
            }
            "setPermissions" => {
                let id = call.params.id.as_deref().ok_or(BAD)?;
                let options = call.params.options.as_ref().unwrap_or(&Value::Null);
                return Ok(permission_rpc::set_permissions(
                    self.instance.clone(),
                    &self.tasks,
                    &self.native,
                    id,
                    options,
                )
                .await);
            }
            "getRawTranscript" => return self.raw_transcript(call, lifecycle).await,
            "getQueuedContinuationState" => return self.cold_state(call, lifecycle).await,
            "getSessionMessages" => return self.session_messages(call, lifecycle).await,
            _ => {}
        }
        let rows = self.session_rows(call, lifecycle)?;
        match call.method() {
            "getSession" => {
                let rows = self.official_rows(rows);
                let found = rows
                    .into_iter()
                    .find(|s| Some(s.id.as_str()) == call.params.id.as_deref());
                Ok(json!(found))
            }
            "listSessions" => {
                let options = call.params.options.as_ref().unwrap_or(&Value::Null);
                let cwd = options["cwd"].as_str();
                let limit = options["limit"].as_u64().map(|n| n as usize);
                Ok(json!(official_overlay::scope(
                    self.official_rows(rows),
                    cwd,
                    limit
                )))
            }
            "listActiveSessions" => {
                let options = call.params.options.as_ref().unwrap_or(&Value::Null);
                let mut found = vec![];
                for row in official_overlay::scope(rows, options["cwd"].as_str(), None)
                    .into_iter()
                    .filter(|s| matches!(s.status, AgentStatus::Running | AgentStatus::NeedsInput))
                {
                    let target = SessionAddress {
                        instance: self.instance.reference.clone(),
                        native_session_id: row.id.clone(),
                    };
                    let obs =
                        observe_instance(self.instance.clone(), &target, Path::new(&row.cwd)).await;
                    if let Some(live) = active(row, &obs)? {
                        found.push(live);
                    }
                }
                Ok(json!(found))
            }
            _ => Err(BAD),
        }
    }

    /// Observed rows with the proven official running overlay. Fail open: an
    /// unavailable supervisor leaves the observed rows as they are.
    fn official_rows(&self, rows: Vec<AgentSession>) -> Vec<AgentSession> {
        let now = official_running_edge::now_ms();
        let running = official_running_edge::read(&self.instance.server_root, &self.native).ok();
        official_overlay::merge(rows, running.as_ref(), &self.instance.reference.node.0, now)
    }

    /// Observed rows from the read-only task and native stores. Both handles are
    /// released before any later await.
    fn session_rows(
        &self,
        call: &Call,
        lifecycle: &impl Fn(&str) -> Option<(AgentStatus, i64)>,
    ) -> Result<Vec<AgentSession>, Fault> {
        let open =
            |path: &Path| Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY);
        let tasks = open(&self.tasks).map_err(|_| BAD)?;
        let native = open(&self.native).ok();
        if let Some(db) = &native {
            db.execute_batch("BEGIN").map_err(|_| BAD)?;
        }
        let now = DateTime::<Utc>::from(SystemTime::now()).timestamp_millis();
        self.sessions(&tasks, native.as_ref(), call, now, lifecycle)
    }

    /// Exact native transcript: the unbounded native snapshot first, then the
    /// persisted store. Session-scoped failures keep the closed TS diagnostic
    /// codes; nothing is activated or repaired.
    async fn raw_transcript(
        &self,
        call: &Call,
        lifecycle: &impl Fn(&str) -> Option<(AgentStatus, i64)>,
    ) -> Reply {
        let id = call.params.id.as_deref().ok_or(BAD)?;
        let row = self
            .session_rows(call, lifecycle)
            .ok()
            .and_then(|rows| rows.into_iter().next());
        if let Some(row) = row {
            if let Some(bytes) = native_api::raw_snapshot(self.instance.clone(), &row).await {
                return raw_transcript::export(&bytes, "native-api", native_api::SNAPSHOT_LOCATION);
            }
        }
        let failure = |code| raw_transcript::failure_fault(code);
        let db = Connection::open_with_flags(&self.native, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .map_err(|_| {
                let missing = !self.native.exists();
                failure(if missing {
                    Failure::SourceMissing
                } else {
                    Failure::SourceUnreadable
                })
            })?;
        let bytes =
            native_transcript_db::read(&db, id, native_transcript::MAX_BYTES).map_err(failure)?;
        raw_transcript::export(&bytes, "native-file", &self.native.to_string_lossy())
    }

    /// Cold Queue read. One persisted proof, one existing-only probe, and a fresh
    /// proof that must match before the cold state is reported. Never activates.
    async fn cold_state(
        &self,
        call: &Call,
        lifecycle: &impl Fn(&str) -> Option<(AgentStatus, i64)>,
    ) -> Reply {
        let cold = self.cold_queue.as_ref().ok_or(BAD)?;
        let id = call.params.id.clone().ok_or(BAD)?;
        let session = json!(self.session_rows(call, lifecycle)?.into_iter().next());
        if session.is_null() || cold_continuation::already_loaded(&session) {
            return Ok(session);
        }
        let Ok(before) = cold_read::preflight(&self.native, &id) else {
            // Unavailable emits no observedAtMs, so no clock is read here.
            return Ok(cold_continuation::annotate(
                session,
                &Continuation::Unavailable,
                &id,
                0,
            ));
        };
        let probe = cold_read::probe_live(self.instance.clone(), &before.workspace_path, &id).await;
        let held = match probe {
            Probe::RuntimeNotReady => (cold.held)(&id),
            Probe::Loaded | Probe::Unavailable => None,
        };
        let outcome = match cold_continuation::probe_step(probe, held) {
            Step::Loaded => {
                let fresh = json!(self.session_rows(call, lifecycle)?.into_iter().next());
                return Ok(cold_continuation::mark_loaded(fresh));
            }
            Step::Unavailable => Continuation::Unavailable,
            Step::HumanStop => Continuation::HumanStop,
            Step::CompareFresh => {
                cold_continuation::verdict(&before, &cold_read::preflight(&self.native, &id))
            }
        };
        // Stamped after the fresh proof, right before annotate: the consumer trusts this time.
        let now = DateTime::<Utc>::from(SystemTime::now()).timestamp_millis();
        Ok(cold_continuation::annotate(session, &outcome, &id, now))
    }

    /// Normalized messages through the existing exact, existing-only native read.
    /// The limit is validated before any I/O.
    async fn session_messages(
        &self,
        call: &Call,
        lifecycle: &impl Fn(&str) -> Option<(AgentStatus, i64)>,
    ) -> Reply {
        let limit = resolve_message_limit(call.params.limit)?;
        let Some(row) = self.session_rows(call, lifecycle)?.into_iter().next() else {
            return Ok(Value::Null);
        };
        let reader = ZcodeSessionReader::new(self.instance.clone(), PathBuf::from(&row.cwd))
            .map_err(|_| BAD)?;
        let entry = session_entry(self.instance.reference.clone(), &row.id, &row.cwd);
        let messages = native_api::session_messages(&reader, &entry, limit)
            .await
            .map_err(|_| BAD)?;
        Ok(message_views(&messages, &row.id))
    }

    fn sessions(
        &self,
        tasks: &Connection,
        native: Option<&Connection>,
        call: &Call,
        now: i64,
        lifecycle: &impl Fn(&str) -> Option<(AgentStatus, i64)>,
    ) -> Result<Vec<AgentSession>, Fault> {
        let mut stmt=tasks.prepare("select task_id,workspace_path,coalesce(title,''),coalesce(task_status,''),coalesce(nullif(updated_at,0),created_at,0),model
            from tasks where coalesce(deleted,0)=0 and coalesce(archived,0)=0 and (?1 is null or task_id=?1)
            order by updated_at desc,task_id,rowid desc").map_err(|_|BAD)?;
        let mut cursor = stmt.query([call.params.id.as_deref()]).map_err(|_| BAD)?;
        let mut seen = std::collections::HashSet::new();
        let mut rows = vec![];
        while let Some(row) = cursor.next().map_err(|_| BAD)? {
            let id: String = row.get(0).map_err(|_| BAD)?;
            if id.trim().is_empty() {
                return Err(BAD);
            }
            if !seen.insert(id.clone()) {
                continue;
            }
            let mut cwd: String = row.get(1).map_err(|_| BAD)?;
            let title: String = row.get(2).map_err(|_| BAD)?;
            let raw: String = row.get(3).map_err(|_| BAD)?;
            let task: i64 = row.get(4).map_err(|_| BAD)?;
            let model: Option<String> = row.get(5).map_err(|_| BAD)?;
            let mut updated = 0;
            let mut tail = 0;
            let mut meta = json!({});
            if let Some(db) = native {
                if let Some((path, time)) = db
                    .query_row(
                        "select directory,time_updated from session where id=?",
                        [&id],
                        |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)),
                    )
                    .optional()
                    .map_err(|_| BAD)?
                {
                    if let Some(path) = path.filter(|s| !s.is_empty()) {
                        cwd = path;
                    }
                    updated = time.unwrap_or_default();
                }
                tail = db
                    .query_row(
                        "select case when json_extract(data,'$.role')='assistant'
                    and json_extract(data,'$.finish')='tool-calls' then time_updated else 0 end
                    from message where session_id=? order by sequence desc limit 1",
                        [&id],
                        |r| r.get(0),
                    )
                    .unwrap_or_default();
                if let Some(turn) = last_turn(db, &id)? {
                    meta["nativeLastTurn"] = turn;
                }
            }
            if !Path::new(&cwd).is_absolute() {
                return Err(BAD);
            }
            let status = status(
                &raw,
                task,
                updated,
                lifecycle(&id),
                tail,
                now,
                self.window_ms,
            );
            let at = DateTime::from_timestamp_millis(task.max(updated)).ok_or(BAD)?;
            let session = json!({"id":id,"hostId":self.instance.reference.node.0,"harness":"zcode","cwd":cwd,"title":title,"model":model,"status":status,"needsPermission":status==AgentStatus::NeedsInput,"lastActivity":at.to_rfc3339(),"meta":meta});
            rows.push(serde_json::from_value(session).map_err(|_| BAD)?);
        }
        Ok(rows)
    }
}
