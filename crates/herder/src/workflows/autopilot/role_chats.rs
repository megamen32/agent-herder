//! Role chat resolution for the role guard. The configured summarizer and leader of an account are
//! `session:` references in the owner's session registry; the guard needs their chat ids. The pure
//! functions decide the mapping and the sweep split. `RegistryRoleChats` is the only effect: it
//! reads the registry on every sweep, so a route that appears later is picked up without a restart.
use super::{
    bezbrowser::{self, InstanceSource},
    role_guard::{self, Guard},
    tick_loop::Account,
};
use crate::adapters::browser::draft_route;
use crate::application::target::{RegistryUnavailable, SessionRegistry};
use crate::domain::address::{SessionAddress, SessionRef};
use crate::store::Writer;
use std::path::{Path, PathBuf};

/// Port: the chat id that a configured role reference points at, or None when it cannot be resolved.
pub trait RoleChatResolver {
    fn resolve(&self, session_ref: &str) -> Option<String>;
}

/// Pure: the chat id of a ChatGPT native session id (`chatgpt::<route>`, where the route is the
/// `/c/<id>` id that discovery reads). Draft ids have no route yet, so they are not chats.
pub fn chat_of_native(native: &str) -> Option<String> {
    let route = native.strip_prefix("chatgpt::")?;
    let lowered = route.to_ascii_lowercase();
    if lowered.starts_with("draft%3a") || lowered.starts_with("draft:") {
        return None;
    }
    exact_route(route)
}

/// Pure: a route that is a chat id as discovery reads it: 1 to 128 ASCII letters, digits or dashes.
fn exact_route(route: &str) -> Option<String> {
    let exact = !route.is_empty()
        && route.len() <= 128
        && route.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-');
    exact.then(|| route.to_owned())
}

/// Pure: the chat id of one registry answer. A missing binding, an unavailable registry and a
/// non-ChatGPT binding all resolve to None.
pub fn chat_of_registry(row: Result<Option<SessionAddress>, RegistryUnavailable>) -> Option<String> {
    chat_of_registry_with(row, |_| None)
}

/// Pure: the draft key (`draft:<uuid>`) of a ChatGPT draft native id, or None for any other id.
/// A draft binding is immutable; its chat route is only known from the draft record.
pub fn draft_key_of_native(native: &str) -> Option<String> {
    let route = native.strip_prefix("chatgpt::")?;
    let lowered = route.to_ascii_lowercase();
    let uuid = lowered
        .strip_prefix("draft%3a")
        .map(|_| &route[8..])
        .or_else(|| lowered.strip_prefix("draft:").map(|_| &route[6..]))?;
    Some(format!("draft:{uuid}"))
}

/// Pure: the chat id of a draft record's remote route, when the route is a valid chat id.
pub fn chat_of_draft(remote: Option<&str>) -> Option<String> {
    remote.and_then(exact_route)
}

/// Pure: the chat id of one registry answer. A draft binding resolves through `draft_route`, the
/// route its draft record holds; a draft without a route yet resolves to None (fail open).
pub fn chat_of_registry_with(
    row: Result<Option<SessionAddress>, RegistryUnavailable>,
    draft_route: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    match row {
        Ok(Some(address)) => match draft_key_of_native(&address.native_session_id) {
            Some(key) => chat_of_draft(draft_route(&key).as_deref()),
            None => chat_of_native(&address.native_session_id),
        },
        Ok(None) | Err(RegistryUnavailable) => None,
    }
}

/// Pure: where the draft records of one account live, from its instance profile. None when the
/// profile has no instance, no account scope, or no draft root to read from.
pub fn draft_routes(profile: &str, sources: &[InstanceSource], root: Option<&Path>) -> Option<DraftRoutes> {
    let instance = bezbrowser::instance_name(profile);
    let scope = sources
        .iter()
        .find(|source| source.instance == instance)?
        .ahap_env
        .get("AHAP_BROWSER_ACCOUNT_SCOPE")?;
    Some(DraftRoutes { root: root?.to_path_buf(), scope: scope.clone() })
}

/// Pure over the port: the roles of an account as chat ids, summarizer first, leader second.
pub fn resolve_roles(resolver: &dyn RoleChatResolver, account: &Account) -> Vec<Option<String>> {
    vec![resolver.resolve(&account.summarizer), resolver.resolve(&account.leader)]
}

/// Pure: the chats to settle, and the skip warning for each discovered chat that is a role chat.
/// A skipped chat is never settled, so it is not counted in the sweep answer.
pub fn settle_chats(chats: &[Option<String>], role_chats: &[String]) -> (Vec<String>, Vec<String>) {
    chats.iter().flatten().fold((Vec::new(), Vec::new()), |(mut settle, mut warnings), chat| {
        match role_guard::decide(chat, role_chats) {
            Guard::Start => settle.push(chat.clone()),
            Guard::Skip(reason) => warnings.push(reason),
        }
        (settle, warnings)
    })
}

/// Where the ChatGPT draft records of one account live: the draft root and the account scope that
/// names the account's directory inside it (`AHAP_BROWSER_ACCOUNT_SCOPE` of its instance profile).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DraftRoutes {
    pub root: PathBuf,
    pub scope: String,
}

/// Effect: the production resolver over the owner's session registry (`state.db`) and the draft
/// records of the account. Without a database path, or when a read fails, the reference is unresolved.
pub struct RegistryRoleChats {
    pub db: Option<PathBuf>,
    pub drafts: Option<DraftRoutes>,
}

impl RegistryRoleChats {
    fn draft_route(&self, key: &str) -> Option<String> {
        let routes = self.drafts.as_ref()?;
        draft_route::remote_route(&routes.root, &routes.scope, key).ok().flatten()
    }
}

impl RoleChatResolver for RegistryRoleChats {
    fn resolve(&self, session_ref: &str) -> Option<String> {
        let db = self.db.as_deref()?;
        let registry = Writer::open_read_only(db).ok()?;
        chat_of_registry_with(registry.resolve(&SessionRef(session_ref.to_owned())), |key| self.draft_route(key))
    }
}

#[cfg(test)]
pub(crate) struct FixedRoles(pub Vec<(&'static str, &'static str)>);

#[cfg(test)]
impl RoleChatResolver for FixedRoles {
    fn resolve(&self, session_ref: &str) -> Option<String> {
        self.0.iter().find(|(from, _)| *from == session_ref).map(|(_, chat)| (*chat).to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::address::{InstanceRef, NodeRef};

    fn address(native: &str) -> SessionAddress {
        SessionAddress {
            instance: InstanceRef { node: NodeRef("node".into()), instance_id: "profile".into() },
            native_session_id: native.into(),
        }
    }

    #[test]
    fn autopilot_role_chats_native_id_maps_to_the_route_chat_id() {
        let cases: Vec<(&str, Option<&str>)> = vec![
            ("chatgpt::abc-123", Some("abc-123")),
            ("chatgpt::draft%3A11111111-1111-4111-8111-111111111111", None),
            ("chatgpt::draft:11111111-1111-4111-8111-111111111111", None),
            ("chatgpt::Draft%3a1", None),
            ("chatgpt::", None),
            ("chatgpt::a/b", None),
            ("chatgpt::a?x=1", None),
            ("deepseek::abc", None),
            ("abc", None),
        ];
        for (native, expected) in cases {
            assert_eq!(chat_of_native(native).as_deref(), expected, "{native}");
        }
    }

    #[test]
    fn autopilot_role_chats_registry_answer_table() {
        let cases: Vec<(Result<Option<SessionAddress>, RegistryUnavailable>, Option<&str>)> = vec![
            (Ok(Some(address("chatgpt::leader-chat"))), Some("leader-chat")),
            (Ok(Some(address("chatgpt::draft%3Ax"))), None),
            (Ok(Some(address("deepseek::leader-chat"))), None),
            (Ok(None), None),
            (Err(RegistryUnavailable), None),
        ];
        for (row, expected) in cases {
            assert_eq!(chat_of_registry(row).as_deref(), expected);
        }
    }

    #[test]
    fn autopilot_role_chats_unknown_reference_resolves_to_none_and_warns() {
        let resolver = FixedRoles(vec![("session:sum", "summarizer-chat")]);
        let account = Account {
            profile: "maha".into(),
            account: "a".into(),
            worker: "w".into(),
            summarizer: "session:sum".into(),
            leader: "session:unknown".into(),
            callback: None,
        };
        let roles = resolve_roles(&resolver, &account);
        assert_eq!(roles, vec![Some("summarizer-chat".to_owned()), None]);
        assert!(role_guard::unresolved_warning("maha", &roles).is_some());
    }

    #[test]
    fn autopilot_role_chats_registry_without_a_database_resolves_nothing() {
        let resolver = RegistryRoleChats { db: None, drafts: None };
        assert_eq!(resolver.resolve("session:leader"), None);
        let missing = RegistryRoleChats { db: Some(std::env::temp_dir().join("autopilot-role-chats-missing-state.db")), drafts: None };
        assert_eq!(missing.resolve("session:leader"), None);
    }

    #[test]
    fn autopilot_role_chats_registry_resolves_a_bound_chatgpt_route_from_the_state_db() {
        use rusqlite::{Connection, functions::FunctionFlags};
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("state.db");
        drop(Writer::create_file(&db).unwrap());
        let connection = Connection::open(&db).unwrap();
        connection
            .create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
                |_| Ok(2),
            )
            .unwrap();
        connection.execute_batch(include_str!("../../store/migration_v1_v2.sql")).unwrap();
        connection
            .execute(
                "INSERT INTO session_bindings(session_ref,node_ref,instance_id,native_session_id) VALUES('session:leader','node','profile-1','chatgpt::leader-chat')",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO session_bindings(session_ref,node_ref,instance_id,native_session_id) VALUES('session:draft','node','profile-1','chatgpt::draft%3Ax')",
                [],
            )
            .unwrap();
        drop(connection);
        let resolver = RegistryRoleChats { db: Some(db), drafts: None };
        assert_eq!(resolver.resolve("session:leader").as_deref(), Some("leader-chat"));
        assert_eq!(resolver.resolve("session:draft"), None);
        assert_eq!(resolver.resolve("session:missing"), None);
    }

    #[test]
    fn autopilot_role_chats_settle_split_skips_role_chats_with_a_reason() {
        let roles = vec!["leader-chat".to_owned(), "summarizer-chat".to_owned()];
        let cases: Vec<(Vec<Option<String>>, Vec<&str>, Vec<&str>)> = vec![
            (vec![], vec![], vec![]),
            (vec![Some("work".into()), None], vec!["work"], vec![]),
            (vec![Some("leader-chat".into()), Some("work".into())], vec!["work"], vec!["chat leader-chat is a configured autopilot role; not started"]),
            (vec![Some("summarizer-chat".into())], vec![], vec!["chat summarizer-chat is a configured autopilot role; not started"]),
        ];
        for (chats, settle, warnings) in cases {
            let (got_settle, got_warnings) = settle_chats(&chats, &roles);
            assert_eq!(got_settle, settle, "{chats:?}");
            assert_eq!(got_warnings, warnings, "{chats:?}");
        }
    }

    const SCOPE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const DRAFT: &str = "d0010000-0000-4000-8000-000000000001";
    const PENDING_DRAFT: &str = "d0010000-0000-4000-8000-000000000002";
    const ROUTE: &str = "c0010000-0000-4000-8000-000000000001";

    fn draft_key(uuid: &str) -> String {
        format!("draft:{uuid}")
    }

    fn source(instance: &str, env: &[(&str, &str)]) -> InstanceSource {
        InstanceSource {
            instance: instance.into(),
            ahap_env: env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
        }
    }

    /// Writes one draft record where the draft store keeps it: `<home>/.local/state/...`, private.
    fn write_draft(root: &Path, uuid: &str, state: &str, remote: Option<&str>) {
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
        let dir = root.join("chatgpt").join(SCOPE);
        std::fs::DirBuilder::new().mode(0o700).recursive(true).create(&dir).unwrap();
        let mut record = serde_json::json!({
            "id": draft_key(uuid), "title": "draft", "state": state, "createdAt": "2026-11-01T10:00:00.000Z",
        });
        if let Some(remote) = remote {
            record["remoteId"] = remote.into();
        }
        let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(dir.join(format!("{uuid}.json"))).unwrap();
        serde_json::to_writer(file, &record).unwrap();
    }

    #[test]
    fn autopilot_role_chats_draft_native_id_maps_to_its_draft_key() {
        let cases: Vec<(&str, Option<String>)> = vec![
            ("chatgpt::draft%3A11111111-1111-4111-8111-111111111111", Some(draft_key("11111111-1111-4111-8111-111111111111"))),
            ("chatgpt::draft:11111111-1111-4111-8111-111111111111", Some(draft_key("11111111-1111-4111-8111-111111111111"))),
            ("chatgpt::Draft%3a1", Some("draft:1".into())),
            ("chatgpt::abc-123", None),
            ("chatgpt::", None),
            ("deepseek::draft%3A1", None),
            ("draft%3A1", None),
        ];
        for (native, expected) in cases {
            assert_eq!(draft_key_of_native(native), expected, "{native}");
        }
    }

    #[test]
    fn autopilot_role_chats_draft_route_must_be_a_chat_id() {
        let cases: Vec<(Option<&str>, Option<&str>)> = vec![
            (Some(ROUTE), Some(ROUTE)),
            (Some("leader-chat"), Some("leader-chat")),
            (None, None),
            (Some(""), None),
            (Some("a/b"), None),
            (Some("a?x=1"), None),
        ];
        for (remote, expected) in cases {
            assert_eq!(chat_of_draft(remote).as_deref(), expected, "{remote:?}");
        }
    }

    #[test]
    fn autopilot_role_chats_registry_answer_resolves_a_draft_through_its_route() {
        let routes = |key: &str| match key {
            k if k == draft_key(DRAFT) => Some(ROUTE.to_owned()),
            _ => None,
        };
        let cases: Vec<(Result<Option<SessionAddress>, RegistryUnavailable>, Option<&str>)> = vec![
            (Ok(Some(address(&format!("chatgpt::draft%3A{DRAFT}")))), Some(ROUTE)),
            (Ok(Some(address(&format!("chatgpt::draft%3A{PENDING_DRAFT}")))), None),
            (Ok(Some(address("chatgpt::plain-chat"))), Some("plain-chat")),
            (Ok(Some(address(&format!("deepseek::draft%3A{DRAFT}")))), None),
            (Ok(None), None),
            (Err(RegistryUnavailable), None),
        ];
        for (row, expected) in cases {
            assert_eq!(chat_of_registry_with(row, routes).as_deref(), expected);
        }
    }

    #[test]
    fn autopilot_role_chats_draft_routes_need_the_profile_scope_and_a_home() {
        let sources = vec![
            source("chatgpt-maha-srv", &[("AHAP_BROWSER_ACCOUNT_SCOPE", SCOPE)]),
            source("chatgpt-noscope-srv", &[]),
        ];
        let root = Path::new("/home/u/.local/state/agent-herder/browser-chat-drafts");
        let cases: Vec<(&str, Option<&Path>, bool)> = vec![
            ("maha", Some(root), true),
            ("maha", None, false),
            ("missing", Some(root), false),
            ("noscope", Some(root), false),
        ];
        for (profile, root, expected) in cases {
            assert_eq!(draft_routes(profile, &sources, root).is_some(), expected, "profile={profile}");
        }
        let routes = draft_routes("maha", &sources, Some(root)).unwrap();
        assert_eq!(routes, DraftRoutes { root: root.into(), scope: SCOPE.into() });
    }

    #[test]
    fn autopilot_role_chats_draft_session_resolves_to_the_route_of_its_draft_record() {
        use rusqlite::{Connection, functions::FunctionFlags};
        let root = tempfile::tempdir().unwrap();
        let db = root.path().join("state.db");
        drop(Writer::create_file(&db).unwrap());
        let connection = Connection::open(&db).unwrap();
        connection
            .create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, |_| Ok(2))
            .unwrap();
        connection.execute_batch(include_str!("../../store/migration_v1_v2.sql")).unwrap();
        for (session, uuid) in [("session:sent", DRAFT), ("session:pending", PENDING_DRAFT), ("session:gone", "d0010000-0000-4000-8000-000000000003")] {
            connection
                .execute(
                    "INSERT INTO session_bindings(session_ref,node_ref,instance_id,native_session_id) VALUES(?1,'node','profile-1',?2)",
                    rusqlite::params![session, format!("chatgpt::draft%3A{uuid}")],
                )
                .unwrap();
        }
        drop(connection);
        let drafts = root.path().join("drafts");
        write_draft(&drafts, DRAFT, "admitted", Some(ROUTE));
        write_draft(&drafts, PENDING_DRAFT, "pending", None);
        let resolver = RegistryRoleChats { db: Some(db), drafts: Some(DraftRoutes { root: drafts, scope: SCOPE.into() }) };
        assert_eq!(resolver.resolve("session:sent").as_deref(), Some(ROUTE));
        assert_eq!(resolver.resolve("session:pending"), None, "a draft without a route yet fails open");
        assert_eq!(resolver.resolve("session:gone"), None, "a draft record that is missing fails open");
    }
}
