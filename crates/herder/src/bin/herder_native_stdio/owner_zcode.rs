//! Owner-scoped native ZCode queue reads and explicit revision-bound resume.
use super::{
    owner_policy::OwnerPolicy, owner_reads::authorize_reference, scoped_profile::OwnerProfile,
};
use herder::{
    adapters::zcode::connection::{
        ZcodeConnectionError, ZcodeInstance,
        queue::{QueueStatus, QueueSubscription},
    },
    application::scoped_stop::{
        ScopedAuthority,
        create_prompt::FreshSessionGrantPolicy,
        zcode_queue::{QueueAdmission, SessionQueue, automation_held},
    },
    auth::identity::{Caller, ConnectionIdentity},
    domain::address::InstanceRef,
};
use rmcp::model::CallToolResult;
use rusqlite::{Connection, OpenFlags};
use herder::application::read_cache::{self, Memo, sqlite_files};
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::OnceLock,
    time::Instant,
};

#[derive(Debug, Clone, PartialEq, Eq)]
struct StoreSession {
    native_session_id: String,
    cwd: String,
    title: Option<String>,
    status: String,
    updated_at_ms: i64,
    archived: bool,
}

fn derive_status(task_status: Option<String>, cli_last_outcome: Option<String>) -> String {
    task_status
        .or(cli_last_outcome)
        .unwrap_or_else(|| "unknown".into())
}

fn open_store(home: &Path) -> Result<Connection, &'static str> {
    let path = home.join(".zcode/v2/tasks-index.sqlite");
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|_| "inventory_store_unavailable")
}

fn map_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoreSession> {
    let status = derive_status(row.get(4)?, row.get(5)?);
    let updated_at_ms = row
        .get::<_, Option<i64>>(6)?
        .or(row.get::<_, Option<i64>>(7)?)
        .unwrap_or(0);
    Ok(StoreSession {
        native_session_id: row.get(0)?,
        cwd: row.get(1)?,
        title: row.get(3)?,
        status,
        updated_at_ms,
        archived: row.get::<_, i64>(8)? != 0,
    })
}

fn memo() -> &'static Memo<Vec<StoreSession>> {
    static MEMO: OnceLock<Memo<Vec<StoreSession>>> = OnceLock::new();
    MEMO.get_or_init(|| Memo::new("zcode owner tasks"))
}

fn store_path(home: &Path) -> PathBuf {
    home.join(".zcode/v2/tasks-index.sqlite")
}

fn load_store(home: &Path) -> Result<Vec<StoreSession>, &'static str> {
    let db = open_store(home)?;
    let mut statement = db
        .prepare(
            "SELECT task_id,workspace_path,workspace_identity,COALESCE(NULLIF(cli_title,''),title),task_status,cli_last_outcome,updated_at,cli_updated_at,COALESCE(archived,0) FROM tasks WHERE deleted=0 AND cli_deleted=0 ORDER BY task_id DESC",
        )
        .map_err(|_| "inventory_schema_unavailable")?;
    let mut rows = statement
        .query([])
        .map_err(|_| "inventory_read_failed")?;
    let mut sessions = Vec::new();
    while let Some(row) = rows.next().map_err(|_| "inventory_read_failed")? {
        // A malformed row outside the requested projection must not poison
        // filtered inventory results. Well-formed rows remain unchanged.
        if let Ok(session) = map_row(row) {
            sessions.push(session);
        }
    }
    Ok(sessions)
}

fn all_sessions(home: &Path) -> Result<Vec<StoreSession>, &'static str> {
    let path = store_path(home);
    memo()
        .get(
            &format!("tasks:{}", path.display()),
            &sqlite_files(&path),
            read_cache::settings_period("zcodeTasks", "reconcileSeconds", 1800, 60, 86400),
            Instant::now(),
            || load_store(home),
        )
}

fn select_sessions(
    all: Vec<StoreSession>,
    cwd: Option<&str>,
    archived: Option<bool>,
    updated_since_ms: Option<i64>,
    cursor: Option<&str>,
    limit: usize,
) -> (Vec<StoreSession>, bool) {
    let filtered = all.into_iter().filter(|session| {
        cwd.is_none_or(|cwd| session.cwd == cwd)
            && archived.is_none_or(|archived| session.archived == archived)
            && updated_since_ms.is_none_or(|ms| session.updated_at_ms >= ms)
            && cursor.is_none_or(|cursor| session.native_session_id.as_str() < cursor)
    });
    let mut sessions = Vec::with_capacity(limit);
    let mut more = false;
    for session in filtered {
        if sessions.len() == limit {
            more = true;
            break;
        }
        sessions.push(session);
    }
    (sessions, more)
}

fn read_store(
    home: &Path,
    cwd: Option<&str>,
    archived: Option<bool>,
    updated_since_ms: Option<i64>,
    cursor: Option<&str>,
    limit: usize,
) -> Result<(Vec<StoreSession>, bool), &'static str> {
    if !(1..=200).contains(&limit) || cursor.is_some_and(|id| id.is_empty() || id.len() > 512) {
        return Err("invalid_inventory_filter");
    }
    if updated_since_ms.is_some_and(|ms| ms < 0) {
        return Err("invalid_inventory_filter");
    }
    Ok(select_sessions(all_sessions(home)?, cwd, archived, updated_since_ms, cursor, limit))
}

fn session_row(session: &StoreSession) -> Value {
    json!({
        "native_session_id": session.native_session_id,
        "cwd": session.cwd,
        "title": session.title,
        "status": session.status,
        "updated_at_ms": session.updated_at_ms,
        "archived": session.archived,
    })
}

#[derive(Clone)]
pub(super) struct Store {
    home: PathBuf,
    instance: InstanceRef,
}

impl Store {
    pub(super) fn new(home: PathBuf, instance: InstanceRef) -> Self {
        Self { home, instance }
    }

    pub(super) fn is_available(&self) -> bool {
        self.home.join(".zcode/v2/tasks-index.sqlite").is_file()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn inventory(
        &self,
        node: &str,
        instance: &str,
        cwd: Option<&str>,
        cursor: Option<&str>,
        limit: Option<u32>,
        archived: Option<bool>,
        updated_since_ms: Option<i64>,
    ) -> CallToolResult {
        inventory_from_store(
            self,
            node,
            instance,
            cwd,
            cursor,
            limit,
            archived,
            updated_since_ms,
        )
    }

    fn find(&self, native_session_id: &str) -> Result<StoreSession, ()> {
        all_sessions(&self.home)
            .map_err(|_| ())?
            .into_iter()
            .find(|session| session.native_session_id == native_session_id)
            .ok_or(())
    }

    pub(super) fn probe(
        &self,
        native_session_id: &str,
    ) -> Result<herder::domain::adapter::SessionSnapshot, ()> {
        let session = self.find(native_session_id)?;
        let activity = match session.status.as_str() {
            "running" | "busy" | "in_progress" => herder::domain::adapter::SessionActivity::Unknown,
            _ => herder::domain::adapter::SessionActivity::ColdPreparable,
        };
        Ok(herder::domain::adapter::SessionSnapshot {
            address: herder::domain::address::SessionAddress {
                instance: self.instance.clone(),
                native_session_id: session.native_session_id,
            },
            human_stop: false,
            activity,
            capabilities: vec![],
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn inventory_from_store(
    store: &Store,
    node: &str,
    instance: &str,
    cwd: Option<&str>,
    cursor: Option<&str>,
    limit: Option<u32>,
    archived: Option<bool>,
    updated_since_ms: Option<i64>,
) -> CallToolResult {
    let limit = limit.unwrap_or(100) as usize;
    if cwd.is_some_and(|path| !Path::new(path).is_absolute() || path.contains('\0')) {
        return CallToolResult::structured_error(
            json!({"code":"invalid_inventory_filter","effect":"none"}),
        );
    }
    let result = read_store(&store.home, cwd, archived, updated_since_ms, cursor, limit).map(
        |(sessions, more)| {
            json!({"sessions":sessions.iter().map(session_row).collect::<Vec<_>>(),
            "next_cursor":sessions.last().map(|s| s.native_session_id.clone()).filter(|_| more),
            "complete":!more,"source":"zcode_tasks_index_sqlite","order":"native_id_desc",
            "node_ref":node,"instance_ref":instance})
        },
    );
    match result {
        Ok(value) => CallToolResult::structured(value),
        Err(code) => CallToolResult::structured_error(json!({"code":code,"effect":"none"})),
    }
}

#[allow(clippy::items_after_test_module)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapping_preserves_store_metadata() {
        let session = StoreSession {
            native_session_id: "sess_test".into(),
            cwd: "/tmp/project".into(),
            title: Some("fixture".into()),
            status: derive_status(Some("interrupted".into()), Some("completed".into())),
            updated_at_ms: 1234,
            archived: false,
        };
        assert_eq!(session.status, "interrupted");
        assert_eq!(session_row(&session)["updated_at_ms"], 1234);
        assert_eq!(session_row(&session)["cwd"], "/tmp/project");
    }

    #[test]
    fn status_derivation_uses_cli_outcome_only_when_task_status_is_missing() {
        assert_eq!(derive_status(None, Some("completed".into())), "completed");
        assert_eq!(derive_status(None, None), "unknown");
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn inventory(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    store: Option<&Store>,
    node: &str,
    instance: &str,
    cwd: Option<&str>,
    cursor: Option<&str>,
    limit: Option<u32>,
    archived: Option<bool>,
    updated_since_ms: Option<i64>,
) -> CallToolResult {
    if !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal) {
        return CallToolResult::structured_error(json!({"code":"unauthorized","effect":"none"}));
    }
    if !super::owner_enroll::profiles::profile(&policy.harness).task_index
        || policy.instance.node.0 != node
        || policy.instance.instance_id != instance
    {
        return CallToolResult::structured_error(
            json!({"code":"owner_profile_mismatch","effect":"none"}),
        );
    }
    let Some(store) = store else {
        return CallToolResult::structured_error(
            json!({"code":"metadata_inventory_not_enabled","effect":"none"}),
        );
    };
    store.inventory(
        node,
        instance,
        cwd,
        cursor,
        limit,
        archived,
        updated_since_ms,
    )
}

pub(super) async fn status(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    store: Option<&Store>,
    native: Option<&NativeQueue>,
    session_ref: &str,
) -> CallToolResult {
    let address = match super::owner_reads::authorize_reference(
        identity,
        policy,
        &policy.instance,
        session_ref,
    ) {
        Ok((canonical, address, _)) => (canonical, address),
        Err(code) => return CallToolResult::structured_error(json!({"code":code,"effect":"none"})),
    };
    let (canonical, address) = address;
    // The index records a previous turn's outcome, even during a new app turn.
    let session = store.and_then(|s| s.find(&address.native_session_id).ok());
    let cwd = session.as_ref().map(|s| Path::new(&s.cwd));
    let observation = match native {
        Some(native) => herder::adapters::zcode::connection::workspace::observe_instance(
            native.instance.clone(),
            &address,
            cwd.unwrap_or(&native.workspace),
        )
        .await,
        None => Value::Null,
    };
    let live = observation["liveStatus"].as_str();
    let active_turn = observation["activeTurnId"].as_str().is_some_and(|id| !id.is_empty());
    let (status, source) = resolve_status(
        live,
        observation["runtimeNotLoaded"] == true,
        session.as_ref().map(|s| s.status.as_str()),
        active_turn,
    );
    // The callbacks of the child stand beside its status, as for every other harness.
    CallToolResult::structured(super::owner_reads::with_callbacks(identity, policy, &policy.instance, &canonical.0, json!({
        "session_ref": session_ref,
        "id": address.native_session_id,
        "harness": policy.harness,
        "cwd": cwd,
        "title": session.as_ref().and_then(|s| s.title.as_deref()),
        "status": status,
        "lastActivity": session.as_ref().map(|s| s.updated_at_ms),
        "source": source,
    })))
}

fn resolve_status(
    live: Option<&str>,
    runtime_not_loaded: bool,
    indexed: Option<&str>,
    active_turn: bool,
) -> (String, &'static str) {
    // A turn can remain active while the user is being asked for approval.
    // Preserve the normalized live status before inferring activity.
    if live == Some("needs_input") {
        return ("needs_input".into(), "zcode_live_session");
    }
    if active_turn {
        return ("running".into(), "zcode_live_session");
    }
    if let Some(live) = live.filter(|status| !status.is_empty()) {
        return (live.to_owned(), "zcode_live_session");
    }
    if runtime_not_loaded && let Some(indexed) = indexed {
        return (indexed.to_owned(), "zcode_tasks_index_sqlite");
    }
    ("unknown".into(), "zcode_runtime_unknown")
}

#[cfg(test)]
mod status_tests {
    use super::{resolve_status, select_sessions, store_path, StoreSession};
    use std::path::Path;

    fn session(id: &str, cwd: &str, updated: i64, archived: bool) -> StoreSession {
        StoreSession { native_session_id: id.into(), cwd: cwd.into(), title: None,
            status: "idle".into(), updated_at_ms: updated, archived }
    }

    #[test]
    fn store_path_is_under_zcode_v2() {
        assert_eq!(store_path(Path::new("/home/u")), Path::new("/home/u/.zcode/v2/tasks-index.sqlite"));
    }

    #[test]
    fn session_selection_obeys_boundaries_cursor_and_pagination() {
        let sessions = vec![session("c", "/a", 20, false), session("b", "/a", 10, false), session("a", "/b", 10, true)];
        let (page, more) = select_sessions(sessions.clone(), Some("/a"), Some(false), Some(10), Some("c"), 1);
        assert_eq!(page.iter().map(|s| s.native_session_id.as_str()).collect::<Vec<_>>(), vec!["b"]);
        assert!(!more);
        let (page, more) = select_sessions(sessions, None, None, None, None, 2);
        assert_eq!(page.len(), 2);
        assert!(more);
    }

    #[test]
    fn status_source_and_active_turn_precedence() {
        for (live, unloaded, indexed, active, expected) in [
            (Some("idle"), false, Some("completed"), false, ("idle", "zcode_live_session")),
            (Some("needs_input"), false, Some("completed"), false, ("needs_input", "zcode_live_session")),
            (Some("needs_input"), false, Some("completed"), true, ("needs_input", "zcode_live_session")),
            (Some("running"), true, Some("completed"), false, ("running", "zcode_live_session")),
            (None, true, Some("completed"), false, ("completed", "zcode_tasks_index_sqlite")),
            (None, false, Some("completed"), false, ("unknown", "zcode_runtime_unknown")),
            (None, true, Some("failed"), false, ("failed", "zcode_tasks_index_sqlite")),
            (Some("completed"), true, Some("completed"), true, ("running", "zcode_live_session")),
            (None, true, None, false, ("unknown", "zcode_runtime_unknown")),
        ] {
            let actual = resolve_status(live, unloaded, indexed, active);
            assert_eq!((actual.0.as_str(), actual.1), expected);
        }
    }
}

pub(super) struct NativeQueue {
    instance: ZcodeInstance,
    workspace: PathBuf,
}

impl NativeQueue {
    pub(super) fn from_profile(profile: &OwnerProfile, instance: &InstanceRef) -> Option<Self> {
        if !super::owner_enroll::profiles::profile(&profile.kind).native_queue
            || profile.ahap_env.get("AHAP_ZCODE_TRANSPORT")?.as_str() != "official-server"
        {
            return None;
        }
        let workspace = PathBuf::from(profile.ahap_env.get("AHAP_ZCODE_CWD")?);
        workspace.is_absolute().then_some(Self {
            instance: ZcodeInstance::new(instance.clone(), profile.code_home.join(".zcode/server"))
                .ok()?,
            workspace,
        })
    }
}

pub(super) async fn call(
    op: &SessionQueue,
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    authority: &ScopedAuthority,
    native: Option<&NativeQueue>,
) -> CallToolResult {
    let target = op.target();
    let denied = |code| CallToolResult::structured_error(json!({"code":code,"effect":"none"}));
    if target.session_id.trim().is_empty()
        || target.session_id.len() > 512
        || target.host_id != policy.instance.node.0
        || !super::owner_enroll::profiles::profile(&policy.harness).native_queue
    {
        return denied("owner_profile_mismatch");
    }
    let (session, address, _) =
        match authorize_reference(identity, policy, &policy.instance, &target.session_id) {
            Ok(binding) if binding.1.native_session_id == target.session_id => binding,
            Ok(_) => return denied("native_session_mismatch"),
            Err(code) => return denied(code),
        };
    let Caller::Principal(actor) = identity.caller() else {
        return denied("unauthorized");
    };
    let Some(native) = native else {
        return CallToolResult::structured(op.unavailable());
    };
    if native.instance.reference != address.instance {
        return denied("owner_profile_mismatch");
    }
    match op {
        SessionQueue::Get { .. } => {
            let Ok(Some(grant)) = policy.session_read_grant(&actor.id, &address.instance, &session)
            else {
                return denied("unauthorized");
            };
            let Ok(held) =
                authority.human_stop_held(identity, &[grant], &session, &address.instance)
            else {
                return CallToolResult::structured(op.unavailable());
            };
            let observation = herder::adapters::zcode::connection::workspace::observe_instance(
                native.instance.clone(),
                &address,
                &native.workspace,
            )
            .await;
            let Ok(mut sub) = QueueSubscription::open(
                native.instance.clone(),
                &native.workspace,
                &address.native_session_id,
            )
            .await
            else {
                let mut result = op.unavailable();
                result["runtimeObservation"] = observation;
                return CallToolResult::structured(result);
            };
            let can_resume = !held
                && !automation_held(&native.workspace)
                && sub.can_resume().await.unwrap_or(false);
            let state = sub.state();
            sub.close().await;
            CallToolResult::structured(
                json!({"target":target,"state":state,"canResume":can_resume,"humanStopHeld":held,"runtimeObservation":observation}),
            )
        }
        SessionQueue::Resume {
            input_id,
            expected_revision,
            ..
        } => {
            let Ok(Some(grant)) =
                policy.session_write_grant(&actor.id, &address.instance, &session)
            else {
                return denied("unauthorized");
            };
            let Ok((resolved, generation)) = authority.resolve_session(
                identity,
                std::slice::from_ref(&grant),
                &session,
                &address.instance,
            ) else {
                return denied("scope_unavailable");
            };
            if resolved != address {
                return denied("native_session_mismatch");
            }
            let mut attempt = match authority.prepare_zcode_queue(
                identity,
                &grant,
                &session,
                &address,
                &generation,
                input_id,
                *expected_revision,
            ) {
                Ok(QueueAdmission::Stored(result)) => return CallToolResult::structured(result),
                Ok(QueueAdmission::Pending(attempt)) => attempt,
                Err(_) => return denied("queue_admission_refused"),
            };
            let pending = || {
                CallToolResult::structured(
                    json!({"target":target,"inputId":input_id,"state":"unknown",
                "nonRetryable":true,"reconciliation":"same_key_native_query_pending"}),
                )
            };
            let Ok(mut sub) = QueueSubscription::open(
                native.instance.clone(),
                &native.workspace,
                &address.native_session_id,
            )
            .await
            else {
                if attempt.dispatch_epoch.is_some() {
                    return pending();
                }
                return CallToolResult::structured(op.unavailable());
            };
            if attempt
                .dispatch_epoch
                .as_ref()
                .is_some_and(|epoch| epoch != sub.log_epoch())
            {
                sub.close().await;
                return pending();
            }
            let outcome = sub
                .resume(
                    input_id,
                    *expected_revision,
                    attempt.allow_send && !automation_held(&native.workspace),
                    attempt.dispatch_epoch.is_some(),
                    |epoch| {
                        if automation_held(&native.workspace) {
                            return Err(ZcodeConnectionError::InvalidInstance);
                        }
                        attempt
                            .mark_dispatch(epoch)
                            .map_err(|_| ZcodeConnectionError::ProtocolError)
                    },
                )
                .await;
            sub.close().await;
            let outcome = match outcome {
                Ok(value) => value,
                Err(_) if attempt.dispatch_epoch.is_none() => {
                    return CallToolResult::structured(op.unavailable());
                }
                Err(_) => return pending(),
            };
            let accepted = matches!(outcome.status, QueueStatus::Accepted);
            let result = json!({"target":target,"inputId":input_id,"state":if accepted {"queued"} else {"not_attempted"},
                "nonRetryable":false,"outcome":outcome.status,"nativeState":outcome.state});
            match attempt.finish(&result, accepted) {
                Ok(()) => CallToolResult::structured(result),
                Err(_) => pending(),
            }
        }
    }
}
