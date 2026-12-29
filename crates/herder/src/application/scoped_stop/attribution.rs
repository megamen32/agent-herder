//! Owner-scoped create/first-delivery attribution in the authority store.
//! First writer wins per session; unknown callers stay null. Pure scope
//! selection has no I/O so tree traversal is testable without SQLite.
use super::ScopedAuthority;
use crate::{
    auth::identity::{Caller, ConnectionIdentity, PrincipalId},
    mcp::catalog::DeliveryPeer,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashSet, VecDeque};

const CREATE_KEY: &str = "created_by";
const DELIVER_KEY: &str = "first_delivered_by";
pub const MAX_SESSIONS: usize = 512;
/// What a create through herder records as `created_by_label`: who asked for
/// the session when no session of its own asked. `started_by` reads them.
pub const LABEL_WORKFLOW: &str = "workflow";
pub const LABEL_WEB_PANEL: &str = "web-panel";
pub const LABEL_CREATE_API: &str = "create-api";

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AttributionRecord {
    #[serde(default)]
    pub callback_disabled: bool,
    pub created_by_session: Option<DeliveryPeer>,
    pub parent_session: Option<DeliveryPeer>,
    pub first_delivered_by_session: Option<DeliveryPeer>,
    /// Fallback for a trusted, non-session caller such as an authenticated client.
    pub created_by_label: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Mine,
    Tree,
    All,
}

pub struct OwnedAttribution {
    pub session_ref: String,
    pub target: DeliveryPeer,
    pub record: AttributionRecord,
}

pub(crate) fn scope_address(peer: &DeliveryPeer) -> (&str, &str, &str) {
    let harness = crate::adapters::ahap_dispatch::manifest::callback_owner(&peer.harness);
    (&peer.host_id, harness, &peer.native_session_id)
}

/// Select only among rows the caller has already been authorized to read.
pub fn selected(
    scope: Scope,
    caller: Option<&DeliveryPeer>,
    rows: &[OwnedAttribution],
) -> HashSet<String> {
    let Some(root) = caller.filter(|_| scope != Scope::All) else {
        return rows.iter().map(|r| r.session_ref.clone()).collect();
    };
    let mut selected = HashSet::new();
    let root = scope_address(root);
    let mut seen = HashSet::from([root]);
    let mut queue = VecDeque::from([root]);
    while let Some(parent) = queue.pop_front() {
        for row in rows {
            if row.record.created_by_session.as_ref().map(scope_address) != Some(parent)
                && !(scope == Scope::Tree
                    && row.record.parent_session.as_ref().map(scope_address) == Some(parent))
            {
                continue;
            }
            let target = scope_address(&row.target);
            if seen.insert(target) {
                selected.insert(row.session_ref.clone());
                if scope == Scope::Tree {
                    queue.push_back(target);
                }
            }
        }
    }
    selected
}

/// The record a create writes. A claude.ai sender named by the create is only
/// the parent: its callback has its own enrollment, and the creator scan must
/// not notify it twice. A bound caller session stays the creator.
pub fn create_record(
    caller: Option<&DeliveryPeer>,
    explicit_parent: Option<&DeliveryPeer>,
    label: Option<&str>,
    callback_disabled: bool,
) -> AttributionRecord {
    AttributionRecord {
        callback_disabled,
        created_by_session: caller
            .or_else(|| explicit_parent.filter(|parent| !crate::application::claude_web_parent::is_claude_web(parent)))
            .cloned(),
        parent_session: explicit_parent.or(caller).cloned(),
        first_delivered_by_session: None,
        created_by_label: label.map(str::to_owned),
    }
}

/// Named creates come only from herder's own machinery: a workflow names its
/// children `wf_…`, every other one is the web panel's, opened by the signed-in owner.
pub fn named_create_label(name: &str) -> &'static str {
    if name.starts_with("wf_") { LABEL_WORKFLOW } else { LABEL_WEB_PANEL }
}

/// A session made before its claude.ai parent was recorded still names that
/// parent in its callback enrollment.
pub fn with_enrolled_parent(mut record: AttributionRecord, sender: Option<DeliveryPeer>) -> AttributionRecord {
    if record.created_by_session.is_none() && record.parent_session.is_none() {
        record.parent_session = sender;
    }
    record
}

/// The admitting request decides. A stored opt-out disables only the fallback
/// to the interrupted attempt's parent, never a newly named sender.
pub fn callback_target(
    opted_out: bool,
    recovered: bool,
    sender: Option<DeliveryPeer>,
    stored: Option<AttributionRecord>,
) -> Option<DeliveryPeer> {
    if opted_out {
        None
    } else if sender.is_some() || !recovered {
        sender
    } else {
        stored.filter(|record| !record.callback_disabled)?.parent_session
    }
}

/// Whether the session was created by, or natively spawned from, the parent.
pub fn child_of(record: &AttributionRecord, parent_native_id: &str) -> bool {
    [&record.created_by_session, &record.parent_session]
        .into_iter()
        .flatten()
        .any(|peer| peer.native_session_id == parent_native_id)
}

/// Only who asked by a named create is known: no session created or parents it
/// yet. Before that label a named create stored nothing at all.
pub fn label_only(record: &AttributionRecord) -> bool {
    matches!(record.created_by_label.as_deref(), Some(LABEL_WORKFLOW | LABEL_WEB_PANEL))
        && record.created_by_session.is_none()
        && record.parent_session.is_none()
        && !record.callback_disabled
}

pub(super) fn valid_parent(peer: &DeliveryPeer) -> bool {
    valid_peer(peer)
}

fn valid_peer(peer: &DeliveryPeer) -> bool {
    let parts = [&peer.host_id, &peer.harness, &peer.native_session_id];
    parts
        .iter()
        .all(|s| !s.trim().is_empty() && s.len() <= 128 && !s.chars().any(char::is_control))
        && parts.iter().map(|s| s.len()).sum::<usize>() <= 256
}

fn valid_label(label: &str) -> bool {
    !label.trim().is_empty() && label.len() <= 128 && !label.chars().any(char::is_control)
}

fn scope_key(session_ref: &str) -> String {
    json!(["attribution", session_ref]).to_string()
}

fn chrono_now() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{seconds}")
}

impl ScopedAuthority {
    /// First writer wins for each field. Missing caller is stored as null.
    /// A storage error never blocks the already authorized mutation.
    pub(super) fn record_attribution(
        &self,
        session_ref: &str,
        caller: Option<&DeliveryPeer>,
        explicit_parent: Option<&DeliveryPeer>,
        fallback_label: Option<&str>,
        callback_disabled: bool,
    ) -> Result<(), ()> {
        if session_ref.is_empty()
            || session_ref.len() > 4096
            || session_ref.chars().any(char::is_control)
            || caller.is_some_and(|peer| !valid_peer(peer))
            || explicit_parent.is_some_and(|peer| !valid_peer(peer))
            || fallback_label.is_some_and(|label| !valid_label(label))
        {
            return Err(());
        }
        let record = create_record(caller, explicit_parent, fallback_label, callback_disabled);
        let scope = scope_key(session_ref);
        // The creator record decides whether the watchdog may continue the session at all, and the
        // caller drops this result: a gate that is merely busy right after a restart must not lose it.
        let (_gate, mut writer) = self.lock_bounded(ENROLL_WAIT).map_err(|_| {
            crate::application::log_queue::line(format!("create attribution: the write gate stayed busy for {ENROLL_WAIT:?}"));
        })?;
        let old: Option<String> = writer
            .connection()
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                params![scope, CREATE_KEY],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| ())?;
        if old.is_some() {
            return Ok(());
        }
        writer
            .connection_mut()
            .execute(
                "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
                 VALUES(?1,?2,?3,1,?4)",
                params![
                    scope,
                    CREATE_KEY,
                    serde_json::to_string(&record).map_err(|_| ())?,
                    chrono_now()
                ],
            )
            .map(|_| ())
            .map_err(|_| ())
    }

    /// First successful authorized delivery fills the field once. Previously
    /// unseen targets are allowed; an unseen target inherits the known first caller.
    pub(super) fn record_first_delivery(
        &self,
        session_ref: &str,
        caller: Option<&DeliveryPeer>,
    ) -> Result<(), ()> {
        if session_ref.is_empty()
            || session_ref.len() > 4096
            || session_ref.chars().any(char::is_control)
            || caller.is_some_and(|peer| !valid_peer(peer))
        {
            return Err(());
        }
        let scope = scope_key(session_ref);
        let (_gate, mut writer) = self.lock().map_err(|_| ())?;
        let connection = writer.connection_mut();
        let existing: Option<String> = connection
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                params![scope, CREATE_KEY],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| ())?;
        // A record holding only who asked (a workflow, the web panel) still lets
        // the first delivering session become the creator, as before that label existed.
        let labelled = existing
            .as_deref()
            .and_then(|raw| serde_json::from_str::<AttributionRecord>(raw).ok())
            .filter(|record| caller.is_some() && label_only(record));
        if existing.is_none() || labelled.is_some() {
            let record = AttributionRecord {
                created_by_session: caller.cloned(),
                parent_session: caller.cloned(),
                first_delivered_by_session: None,
                created_by_label: labelled.and_then(|record| record.created_by_label),
                callback_disabled: false,
            };
            connection
                .execute(
                    "INSERT OR REPLACE INTO settings(scope,setting_key,value_json,revision,updated_at)
                 VALUES(?1,?2,?3,1,?4)",
                    params![
                        scope,
                        CREATE_KEY,
                        serde_json::to_string(&record).map_err(|_| ())?,
                        chrono_now()
                    ],
                )
                .map_err(|_| ())?;
        }
        let filled: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM settings WHERE scope=?1 AND setting_key=?2)",
                params![scope, DELIVER_KEY],
                |r| r.get(0),
            )
            .map_err(|_| ())?;
        if filled {
            return Ok(());
        }
        let caller = caller.cloned();
        let record = AttributionRecord {
            created_by_session: None,
            parent_session: None,
            first_delivered_by_session: caller,
            created_by_label: None,
            callback_disabled: false,
        };
        connection
            .execute(
                "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
             VALUES(?1,?2,?3,1,?4)",
                params![
                    scope,
                    DELIVER_KEY,
                    serde_json::to_string(&record).map_err(|_| ())?,
                    chrono_now()
                ],
            )
            .map(|_| ())
            .map_err(|_| ())
    }

    /// Public read accepts only the configured owner principal.
    pub fn read_attribution(
        &self,
        identity: &ConnectionIdentity,
        owner: &PrincipalId,
        session_ref: &str,
    ) -> Result<Option<AttributionRecord>, &'static str> {
        let Caller::Principal(principal) = identity.caller() else {
            return Err("unauthorized");
        };
        if principal.id != *owner {
            return Err("unauthorized");
        }
        if session_ref.is_empty()
            || session_ref.len() > 4096
            || session_ref.chars().any(char::is_control)
        {
            return Err("invalid_session");
        }
        let scope = scope_key(session_ref);
        let (_gate, writer) = self
            .lock_bounded(std::time::Duration::from_millis(150))
            .map_err(|_| "watch_store_unavailable")?;
        let db = writer.connection();
        let mut record = AttributionRecord {
            created_by_session: None,
            parent_session: None,
            first_delivered_by_session: None,
            created_by_label: None,
            callback_disabled: false,
        };
        let mut found = false;
        for key in [CREATE_KEY, DELIVER_KEY] {
            let raw: Option<String> = db
                .query_row(
                    "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                    params![scope, key],
                    |r| r.get(0),
                )
                .optional()
                .map_err(|_| "watch_store_unavailable")?;
            let Some(raw) = raw else { continue };
            let value: AttributionRecord =
                serde_json::from_str(&raw).map_err(|_| "invalid_attribution_store")?;
            found = true;
            if key == CREATE_KEY {
                record.callback_disabled = value.callback_disabled;
                record.created_by_session = value.created_by_session;
                record.parent_session = value.parent_session;
                record.created_by_label = value.created_by_label;
            } else {
                record.first_delivered_by_session = value.first_delivered_by_session;
            }
        }
        Ok(found.then_some(record))
    }
}

/// How long an enrollment waits for the gate before it is given up and logged.
const ENROLL_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

impl ScopedAuthority {
    /// Fence each short outbox transaction with the configured generation.
    /// No network or harness call may run while this closure holds the gate.
    #[track_caller]
    pub fn callback_store<T>(
        &self,
        f: impl FnOnce(crate::store::Writer) -> T,
    ) -> Result<T, &'static str> {
        let (_gate, writer) = self.lock().map_err(|_| "callback_store_busy")?;
        Ok(f(writer))
    }

    /// Like `callback_store`, for a write that must not be lost to a busy gate, such as the
    /// enrollment of a callback: it queues behind the holder for a bounded time.
    #[track_caller]
    pub fn enroll_store<T>(
        &self,
        f: impl FnOnce(crate::store::Writer) -> T,
    ) -> Result<T, &'static str> {
        let (_gate, writer) = self.lock_bounded(ENROLL_WAIT).map_err(|_| {
            crate::application::log_queue::line(format!("callback enrollment: the write gate stayed busy for {ENROLL_WAIT:?}"));
            "callback_store_busy"
        })?;
        Ok(f(writer))
    }

    /// Persist the transport outcome even if another local writer holds the gate.
    #[track_caller]
    pub fn settle_callback<T>(
        &self,
        f: impl FnOnce(crate::store::Writer) -> T,
    ) -> Result<T, &'static str> {
        let (_gate, writer) = self.lock_wait().map_err(|_| "callback_store_unavailable")?;
        Ok(f(writer))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(id: &str) -> DeliveryPeer {
        DeliveryPeer {
            host_id: "local".into(),
            harness: "codex".into(),
            native_session_id: id.into(),
        }
    }

    #[test]
    fn a_claude_web_creator_is_recorded_only_as_the_parent() {
        let cloud = DeliveryPeer {
            host_id: "claude-web".into(),
            harness: "claude".into(),
            native_session_id: "session_01abc".into(),
        };
        let agent = peer("agent");
        let cases = [
            (Some(&cloud), None, Some(&cloud), Some(&cloud)),
            (Some(&agent), Some(&cloud), Some(&agent), Some(&cloud)),
            (Some(&agent), None, Some(&agent), Some(&agent)),
            (None, Some(&cloud), None, Some(&cloud)),
            (None, Some(&agent), Some(&agent), Some(&agent)),
            (None, None, None, None),
        ];
        for (caller, parent_sender, created, parent) in cases {
            let record = create_record(caller, parent_sender, Some("label"), true);
            assert_eq!(record.created_by_session.as_ref(), created);
            assert_eq!(record.parent_session.as_ref(), parent);
            assert!(record.callback_disabled);
            assert_eq!(record.created_by_label.as_deref(), Some("label"));
        }
    }

    #[test]
    fn an_enrolled_parent_fills_only_an_unattributed_record() {
        let sender = Some(peer("cloud"));
        let empty = with_enrolled_parent(AttributionRecord::default(), sender.clone());
        assert_eq!(empty.parent_session, sender);
        let known = AttributionRecord {
            created_by_session: Some(peer("agent")),
            ..Default::default()
        };
        assert_eq!(with_enrolled_parent(known.clone(), sender.clone()), known);
        assert_eq!(with_enrolled_parent(AttributionRecord::default(), None), AttributionRecord::default());
    }

    #[test]
    fn callback_target_follows_the_admitting_request() {
        let stored = |disabled: bool| AttributionRecord {
            callback_disabled: disabled,
            parent_session: Some(peer("stored")),
            ..Default::default()
        };
        let cases = [
            (true, true, Some("sender"), Some(stored(false)), None),
            (true, false, Some("sender"), None, None),
            (false, false, Some("sender"), Some(stored(false)), Some("sender")),
            (false, false, None, None, None),
            (false, true, Some("sender"), Some(stored(false)), Some("sender")),
            (false, true, None, Some(stored(false)), Some("stored")),
            (true, true, None, Some(stored(false)), None),
            (false, true, None, Some(stored(true)), None),
            (false, true, None, None, None),
            // The recovering request's sender stands in when the stored record names no parent.
            (false, true, Some("sender"), None, Some("sender")),
            (false, true, Some("sender"), Some(AttributionRecord::default()), Some("sender")),
            (false, true, Some("sender"), Some(stored(true)), Some("sender")),
        ];
        for (opted_out, recovered, sender, record, expected) in cases {
            let target = callback_target(opted_out, recovered, sender.map(peer), record.clone());
            assert_eq!(target.map(|p| p.native_session_id), expected.map(str::to_owned));
        }
    }

    #[test]
    fn a_named_create_label_leaves_room_for_the_first_delivering_session() {
        assert_eq!(named_create_label("wf_job_step_g1"), LABEL_WORKFLOW);
        assert_eq!(named_create_label("my chat"), LABEL_WEB_PANEL);
        let label = |text: &str| AttributionRecord { created_by_label: Some(text.into()), ..Default::default() };
        assert!(label_only(&label(LABEL_WORKFLOW)));
        assert!(label_only(&label(LABEL_WEB_PANEL)));
        // A create through the API stored a record before this label, too: it stays first.
        assert!(!label_only(&label(LABEL_CREATE_API)));
        let created = AttributionRecord { created_by_session: Some(peer("a")), ..label(LABEL_WORKFLOW) };
        assert!(!label_only(&created));
    }

    #[test]
    fn child_of_matches_creator_or_parent_by_native_id() {
        let record = |created: Option<&str>, parent: Option<&str>| AttributionRecord {
            created_by_session: created.map(peer),
            parent_session: parent.map(peer),
            ..Default::default()
        };
        let cases = [
            (record(Some("p"), None), true),
            (record(None, Some("p")), true),
            (record(Some("q"), Some("r")), false),
            (record(None, None), false),
        ];
        for (row, expected) in cases {
            assert_eq!(child_of(&row, "p"), expected, "{row:?}");
        }
    }

    #[test]
    fn scope_uses_only_visible_rows_and_terminates_on_cycles() {
        let row = |id: &str, creator: Option<&str>, parent: Option<&str>| OwnedAttribution {
            target: peer(id),
            session_ref: id.into(),
            record: AttributionRecord {
                created_by_session: creator.map(peer),
                parent_session: parent.map(peer),
                ..Default::default()
            },
        };
        let rows = [
            row("one", Some("a"), None),
            row("two", None, Some("one")),
            row("a", None, Some("two")),
            row("unknown", None, None),
        ];
        for (scope, caller, expected) in [
            (Scope::Mine, Some("a"), vec!["one"]),
            (Scope::Tree, Some("a"), vec!["one", "two"]),
            (Scope::Mine, Some("b"), vec![]),
            (Scope::Mine, None, vec!["a", "one", "two", "unknown"]),
        ] {
            let found = selected(scope, caller.map(peer).as_ref(), &rows);
            assert_eq!(found, expected.into_iter().map(String::from).collect());
        }
    }

    #[test]
    fn openchamber_and_opencode_aliases_match_only_on_the_same_host_and_session() {
        let parent = DeliveryPeer {
            harness: "openchamber".into(),
            ..peer("parent")
        };
        let rows = [OwnedAttribution {
            target: peer("child"),
            session_ref: "child".into(),
            record: AttributionRecord {
                created_by_session: Some(parent.clone()),
                ..Default::default()
            },
        }];
        let caller = DeliveryPeer {
            harness: "opencode".into(),
            ..parent
        };
        assert_eq!(
            selected(Scope::Mine, Some(&caller), &rows),
            HashSet::from(["child".into()])
        );
        for other in [
            DeliveryPeer {
                host_id: "different".into(),
                ..caller.clone()
            },
            DeliveryPeer {
                native_session_id: "different".into(),
                ..caller
            },
        ] {
            assert!(selected(Scope::Mine, Some(&other), &rows).is_empty());
        }
    }
}
