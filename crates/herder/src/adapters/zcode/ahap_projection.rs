//! Opt-in ZCode observer. No workspace initialization, cold load or queue mutation.
use super::archive;
use super::cold_continuation::{self, Continuation, Probe, Step};
use super::cold_read::{self, ColdQueue};
use super::connection::{ZcodeConnection, ZcodeInstance, workspace::observe_instance};
use super::create_model;
use super::directory::bare;
use super::message_view::{message_views, resolve_message_limit, session_entry};
use super::native_api;
use super::native_transcript::{self, Failure};
use super::native_transcript_db;
use super::official_overlay;
use super::official_running_edge;
use super::permission_rpc;
use super::raw_transcript;
use super::read::ZcodeSessionReader;
use crate::adapters::ahap_contract::{AgentSession, AgentStatus, EventKind, HarnessEvent, Project};
#[cfg(test)]
use crate::adapters::ahap_dispatch::stdio;
use crate::adapters::ahap_dispatch::{Call, Fault, Profile};
use crate::application::read_cache::{self, Memo, sqlite_files};
use crate::domain::address::SessionAddress;
use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

mod serve;
#[cfg(test)]
mod tests;
#[cfg(test)]
use serve::{METHODS, profile};

const BAD: Fault = Fault {
    code: -32000,
    message: "Invalid or unavailable ZCode observation",
    data: None,
};
type Reply = Result<Value, Fault>;

/// Terminal and explicit-error/input states never consult the last-message
/// tail. Do not fetch a potentially large JSON row solely to discard it.
fn tail_relevant(raw: &str) -> bool {
    ![
        "completed",
        "aborted",
        "cancelled",
        "canceled",
        "stopped",
        "error",
        "waiting",
        "needs_input",
    ]
    .iter()
    .any(|state| raw.eq_ignore_ascii_case(state))
}

fn tail_for_status(raw: &str, read: impl FnOnce() -> i64) -> i64 {
    if tail_relevant(raw) { read() } else { 0 }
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
    if tail_relevant(&raw) && tail > mark.map_or(0, |m| m.1) && tail <= now && recent(tail) {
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
    let mut rows = query.query([id]).map_err(|_| BAD)?;
    let Some(row) = rows.next().map_err(|_| BAD)? else {
        return Ok(None);
    };
    // A session without a turn row cannot emit nativeLastTurn. Avoid reading
    // session_input pages when there is no turn to compare their time against.
    let latest = db
        .query_row(
            "select max(time_created) from session_input where session_id=?",
            [id],
            |r| r.get::<_, Option<i64>>(0),
        )
        .unwrap_or_default();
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

#[derive(Clone, PartialEq)]
struct TaskFact {
    id: String,
    workspace_path: String,
    title: String,
    status: String,
    updated_at: i64,
    model: Option<String>,
}

#[derive(Clone, Default, PartialEq)]
struct NativeFact {
    directory: Option<String>,
    updated: i64,
    tail: i64,
    last_turn: Option<Value>,
}

fn tasks_memo() -> &'static Memo<Vec<TaskFact>> {
    static MEMO: OnceLock<Memo<Vec<TaskFact>>> = OnceLock::new();
    MEMO.get_or_init(|| Memo::new("zcode tasks"))
}

fn native_memo() -> &'static Memo<NativeFact> {
    static MEMO: OnceLock<Memo<NativeFact>> = OnceLock::new();
    MEMO.get_or_init(|| Memo::new("zcode native"))
}

fn tasks_key(path: &Path) -> String {
    format!("tasks:{}", path.display())
}

fn native_key(path: &Path, id: &str, tail_relevant: bool) -> String {
    format!("native:{}:{id}:{}", path.display(), u8::from(tail_relevant))
}

fn reconcile_period() -> Duration {
    read_cache::settings_period("zcodeTasks", "reconcileSeconds", 1800, 60, 86400)
}

fn load_tasks(path: &Path) -> Result<Vec<TaskFact>, ()> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|_| ())?;
    let mut stmt = db
        .prepare(
            "select task_id,workspace_path,coalesce(title,''),coalesce(task_status,''),coalesce(nullif(updated_at,0),created_at,0),model
             from tasks where coalesce(deleted,0)=0 and coalesce(archived,0)=0
             order by updated_at desc,task_id,rowid desc",
        )
        .map_err(|_| ())?;
    let mut cursor = stmt.query([]).map_err(|_| ())?;
    let mut rows = Vec::new();
    while let Some(row) = cursor.next().map_err(|_| ())? {
        let id: String = row.get(0).map_err(|_| ())?;
        if id.trim().is_empty() {
            return Err(());
        }
        rows.push(TaskFact {
            id,
            workspace_path: row.get(1).map_err(|_| ())?,
            title: row.get(2).map_err(|_| ())?,
            status: row.get(3).map_err(|_| ())?,
            updated_at: row.get(4).map_err(|_| ())?,
            model: row.get(5).map_err(|_| ())?,
        });
    }
    Ok(rows)
}

enum NativeReadError {
    Open,
    Query,
}

fn load_native_fact(db: &Connection, id: &str, raw: &str) -> Result<NativeFact, NativeReadError> {
    // All native fields in one task observation must describe one SQLite snapshot.
    let tx = db
        .unchecked_transaction()
        .map_err(|_| NativeReadError::Open)?;
    let mut fact = NativeFact::default();
    if let Some((directory, time)) = tx
        .query_row(
            "select directory,time_updated from session where id=?",
            [id],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, Option<i64>>(1)?)),
        )
        .optional()
        .map_err(|_| NativeReadError::Query)?
    {
        fact.directory = directory;
        fact.updated = time.unwrap_or_default();
    }
    fact.tail = tail_for_status(raw, || {
        tx.query_row(
            "select case when json_extract(data,'$.role')='assistant'
             and json_extract(data,'$.finish')='tool-calls' then time_updated else 0 end
             from message where session_id=? order by sequence desc limit 1",
            [id],
            |r| r.get(0),
        )
        .unwrap_or_default()
    });
    fact.last_turn = last_turn(&tx, id).map_err(|_| NativeReadError::Query)?;
    tx.rollback().map_err(|_| NativeReadError::Query)?;
    Ok(fact)
}

fn native_fact_with_connection(
    path: &Path,
    id: &str,
    raw: &str,
    period: Duration,
    now: Instant,
    db: &mut Option<Connection>,
    attempted: &mut bool,
) -> Result<NativeFact, Fault> {
    if !path.is_file() {
        return Ok(NativeFact::default());
    }
    match native_memo().get(
        &native_key(path, id, tail_relevant(raw)),
        &sqlite_files(path),
        period,
        now,
        || {
            if !*attempted {
                *attempted = true;
                *db = Some(
                    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
                        .map_err(|_| NativeReadError::Open)?,
                );
            }
            let Some(db) = db.as_ref() else {
                return Err(NativeReadError::Open);
            };
            load_native_fact(db, id, raw)
        },
    ) {
        Ok(fact) => Ok(fact),
        Err(NativeReadError::Open) => Ok(NativeFact::default()),
        Err(NativeReadError::Query) => Err(BAD),
    }
}

/// A ZCode event invalidates exactly what it says changed: a message only the
/// native facts of that session, any other event the task list too.
pub(super) fn note_event(tasks: &Path, native: &Path, event: &HarnessEvent) {
    let Some(id) = event.session_id.as_deref() else {
        return;
    };
    native_memo().forget(&native_key(native, id, true));
    native_memo().forget(&native_key(native, id, false));
    if event.kind != EventKind::MessageUpdated {
        tasks_memo().forget(&tasks_key(tasks));
    }
}

impl Observer {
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
            // The live registry a create checks its model against, not the saved config.
            "listModels" => {
                let mut conn = ZcodeConnection::open(self.instance.clone())
                    .await
                    .map_err(|_| BAD)?;
                let view = conn
                    .request(
                        "model-selection",
                        "getView",
                        json!([]),
                        Duration::from_secs(5),
                    )
                    .await;
                let _ = conn.close().await;
                return Ok(json!(create_model::pins(&view.map_err(|_| BAD)?.payload)));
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

    /// Observed rows from the read-only task and native stores. The stores are
    /// read again only after a file change, an event or the rare reconcile.
    fn session_rows(
        &self,
        call: &Call,
        lifecycle: &impl Fn(&str) -> Option<(AgentStatus, i64)>,
    ) -> Result<Vec<AgentSession>, Fault> {
        let period = reconcile_period();
        let now = Instant::now();
        let tasks = tasks_memo()
            .get(
                &tasks_key(&self.tasks),
                &sqlite_files(&self.tasks),
                period,
                now,
                || load_tasks(&self.tasks),
            )
            .map_err(|_| BAD)?;
        let wall = DateTime::<Utc>::from(SystemTime::now()).timestamp_millis();
        // Lazily reuse one read-only connection for native-cache misses in this
        // inventory pass; each fact starts its own read transaction.
        let mut native_db = None;
        let mut native_attempted = false;
        let mut rows = Vec::new();
        for task in select_tasks(&tasks, call.params.id.as_deref()) {
            let fact = native_fact_with_connection(
                &self.native,
                &task.id,
                &task.status,
                period,
                now,
                &mut native_db,
                &mut native_attempted,
            )?;
            rows.push(project_session(
                task,
                fact,
                &self.instance.reference.node.0,
                lifecycle(&task.id),
                wall,
                self.window_ms,
            )?);
        }
        Ok(rows)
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

    /// Queue admission read. The live runtime answers first; an unloaded session is reported
    /// cold only when the persisted proof matches before and after it. Never activates.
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
        let before = cold_read::preflight(&self.native, &id);
        let workspace = cold_continuation::probe_workspace(&before, &session).ok_or(BAD)?;
        let live = cold_read::read_live(self.instance.clone(), workspace, &id).await;
        let probe = match &live {
            Ok(payload) => cold_continuation::probe_from_payload(&id, payload),
            Err(message) => cold_continuation::probe_from_remote_error(message),
        };
        let held = match probe {
            Probe::RuntimeNotReady => (cold.held)(&id),
            Probe::Loaded | Probe::Unavailable => None,
        };
        let outcome = match (cold_continuation::probe_step(probe, held), &before) {
            (Step::Loaded, _) => {
                let fresh = json!(self.session_rows(call, lifecycle)?.into_iter().next());
                let status = live.as_ref().ok().and_then(cold_continuation::live_status);
                return Ok(cold_continuation::mark_loaded(fresh, status));
            }
            (Step::Unavailable, _) | (Step::CompareFresh, Err(_)) => Continuation::Unavailable,
            (Step::HumanStop, _) => Continuation::HumanStop,
            (Step::CompareFresh, Ok(before)) => {
                cold_continuation::verdict(before, &cold_read::preflight(&self.native, &id))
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
        let messages = native_api::session_messages(&reader, &entry, &self.native, limit)
            .await
            .map_err(|_| BAD)?;
        Ok(message_views(&messages, &row.id))
    }
}

fn select_tasks<'a>(tasks: &'a [TaskFact], wanted: Option<&str>) -> Vec<&'a TaskFact> {
    let mut seen = std::collections::HashSet::new();
    tasks
        .iter()
        .filter(|task| wanted.is_none_or(|id| id == task.id) && seen.insert(task.id.as_str()))
        .collect()
}

fn project_session(
    task: &TaskFact,
    fact: NativeFact,
    host: &str,
    lifecycle: Option<(AgentStatus, i64)>,
    now: i64,
    window: i64,
) -> Result<AgentSession, Fault> {
    // The index repeats the registered root; the native session directory wins.
    let cwd = bare(
        fact.directory
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&task.workspace_path),
    );
    if !Path::new(cwd).is_absolute() {
        return Err(BAD);
    }
    let status = status(
        &task.status,
        task.updated_at,
        fact.updated,
        lifecycle,
        fact.tail,
        now,
        window,
    );
    let at = DateTime::from_timestamp_millis(task.updated_at.max(fact.updated)).ok_or(BAD)?;
    let mut meta = json!({});
    if let Some(turn) = fact.last_turn {
        meta["nativeLastTurn"] = turn;
    }
    serde_json::from_value(json!({
        "id":task.id, "hostId":host, "harness":"zcode", "cwd":cwd,
        "title":task.title, "model":task.model, "status":status,
        "needsPermission":status==AgentStatus::NeedsInput,
        "lastActivity":at.to_rfc3339(), "meta":meta,
    }))
    .map_err(|_| BAD)
}
