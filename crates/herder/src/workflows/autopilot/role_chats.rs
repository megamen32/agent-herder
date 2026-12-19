//! Role chat resolution for the role guard. The configured summarizer and leader of an account are
//! `session:` references in the owner's session registry; the guard needs their chat ids. The pure
//! functions decide the mapping and the sweep split. `RegistryRoleChats` is the only effect: it
//! reads the registry on every sweep, so a route that appears later is picked up without a restart.
use super::{role_guard::{self, Guard}, tick_loop::Account};
use crate::application::target::{RegistryUnavailable, SessionRegistry};
use crate::domain::address::{SessionAddress, SessionRef};
use crate::store::Writer;
use std::path::PathBuf;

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
    let exact = !route.is_empty()
        && route.len() <= 128
        && route.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-');
    exact.then(|| route.to_owned())
}

/// Pure: the chat id of one registry answer. A missing binding, an unavailable registry and a
/// non-ChatGPT binding all resolve to None.
pub fn chat_of_registry(row: Result<Option<SessionAddress>, RegistryUnavailable>) -> Option<String> {
    match row {
        Ok(Some(address)) => chat_of_native(&address.native_session_id),
        Ok(None) | Err(RegistryUnavailable) => None,
    }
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

/// Effect: the production resolver over the owner's session registry (`state.db`). Without a
/// database path, or when the registry cannot be read, every reference is unresolved.
pub struct RegistryRoleChats {
    pub db: Option<PathBuf>,
}

impl RoleChatResolver for RegistryRoleChats {
    fn resolve(&self, session_ref: &str) -> Option<String> {
        let db = self.db.as_deref()?;
        let registry = Writer::open_read_only(db).ok()?;
        chat_of_registry(registry.resolve(&SessionRef(session_ref.to_owned())))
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
        let resolver = RegistryRoleChats { db: None };
        assert_eq!(resolver.resolve("session:leader"), None);
        let missing = RegistryRoleChats { db: Some(std::env::temp_dir().join("autopilot-role-chats-missing-state.db")) };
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
        let resolver = RegistryRoleChats { db: Some(db) };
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
}
