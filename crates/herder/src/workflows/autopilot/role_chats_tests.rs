//! Tests of the role chat resolution: the pure mapping, the reasons and the draft root derivation.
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
        instance: None, mention: None, model: None,
    };
    let roles = inspect_roles(&resolver, &account);
    assert_eq!(chats_of(&roles), vec![Some("summarizer-chat".to_owned()), None]);
    let warning = role_guard::unresolved_warning("maha", &unresolved_reasons(&roles)).expect("one unresolved role");
    assert!(warning.contains("session:unknown has no binding"), "{warning}");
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
    let root = private_tempdir();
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

/// A temp directory the draft store accepts as its root: it refuses a root that is group- or world-writable,
/// and a host with umask 002 hands out 0775 directories.
fn private_tempdir() -> tempfile::TempDir {
    let directory = tempfile::tempdir().unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    directory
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
        home: None,
    }
}

/// Writes one draft record where the draft store keeps it: `<home>/.local/state/...`, private.
#[cfg(unix)]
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
    let root = Path::new("/instance/home/.local/state/agent-herder/browser-chat-drafts");
    let routes = |key: &str| match key {
        k if k == draft_key(DRAFT) => DraftRead::Route(ROUTE.to_owned()),
        _ => DraftRead::NotSent,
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
        assert_eq!(inspect_row(row, Some(root), routes).chat().as_deref(), expected);
    }
}

#[test]
fn autopilot_role_chats_draft_read_maps_each_lookup_to_one_state() {
    let cases: Vec<(io::Result<Option<String>>, DraftRead)> = vec![
        (Ok(Some(ROUTE.into())), DraftRead::Route(ROUTE.into())),
        (Ok(None), DraftRead::NotSent),
        (Err(io::Error::from(io::ErrorKind::NotFound)), DraftRead::Missing),
        (Err(io::Error::from(io::ErrorKind::InvalidData)), DraftRead::Unreadable),
        (Err(io::Error::from(io::ErrorKind::PermissionDenied)), DraftRead::Unreadable),
    ];
    for (lookup, expected) in cases {
        assert_eq!(draft_read(lookup), expected);
    }
}

#[test]
fn autopilot_role_chats_classify_reads_a_draft_only_under_a_root() {
    let root = Path::new("/home/u/.local/state/agent-herder/browser-chat-drafts");
    let read = || DraftRead::Route(ROUTE.into());
    assert_eq!(classify("chatgpt::plain", Some(root), |_| panic!("not a draft")), Inspection::Chat("plain".into()));
    assert_eq!(classify("deepseek::x", Some(root), |_| panic!("not a draft")), Inspection::NotChatGpt);
    assert_eq!(
        classify(&format!("chatgpt::draft%3A{DRAFT}"), Some(root), |_| read()),
        Inspection::Draft { key: draft_key(DRAFT), read: read(), root: Some(root.to_path_buf()) },
    );
    assert_eq!(
        classify(&format!("chatgpt::draft%3A{DRAFT}"), None, |_| panic!("no root, no read")),
        Inspection::Draft { key: draft_key(DRAFT), read: DraftRead::NoRoot, root: None },
    );
}

#[test]
fn autopilot_role_chats_reason_names_why_a_reference_is_unresolved() {
    let root = Path::new("/home/roomhacker/herder-artifacts/chatgpt-maha-srv/home/.local/state/agent-herder/browser-chat-drafts");
    let at = sanitize(&root.display().to_string());
    let draft = |read| Inspection::Draft { key: draft_key(DRAFT), read, root: Some(root.to_path_buf()) };
    let cases: Vec<(Inspection, Option<String>)> = vec![
        (Inspection::Chat("leader".into()), None),
        (draft(DraftRead::Route(ROUTE.into())), None),
        (Inspection::Unbound, Some("session:r has no binding in the session registry".into())),
        (Inspection::Unavailable, Some("session:r cannot be checked: the session registry is unreadable".into())),
        (Inspection::NotChatGpt, Some("session:r is not bound to a ChatGPT chat".into())),
        (draft(DraftRead::NotSent), Some(format!("session:r is draft draft:{DRAFT}, which has no remote id yet (not sent)"))),
        (draft(DraftRead::Route("a/b".into())), Some(format!("session:r is draft draft:{DRAFT}, whose route is not a chat id"))),
        (draft(DraftRead::Missing), Some(format!("session:r is draft draft:{DRAFT}: no draft record under {at}"))),
        (draft(DraftRead::Unreadable), Some(format!("session:r is draft draft:{DRAFT}: its draft record under {at} is unreadable"))),
        (
            Inspection::Draft { key: draft_key(DRAFT), read: DraftRead::NoRoot, root: None },
            Some(format!("session:r is draft draft:{DRAFT}: no draft root (the instance profile has no code_home or account scope)")),
        ),
    ];
    for (inspection, expected) in cases {
        assert_eq!(reason("session:r", &inspection), expected, "{inspection:?}");
    }
    assert!(!at.contains("/home/roomhacker"), "the draft root is sanitized: {at}");
}

#[test]
fn autopilot_role_chats_unresolved_reasons_keep_role_order_and_skip_resolved() {
    let roles = vec![
        ("session:sum".to_owned(), Inspection::Chat("summarizer-chat".into())),
        ("session:lead".to_owned(), Inspection::Unbound),
    ];
    assert_eq!(unresolved_reasons(&roles), vec!["session:lead has no binding in the session registry".to_owned()]);
    assert_eq!(chats_of(&roles), vec![Some("summarizer-chat".to_owned()), None]);
}

#[test]
fn autopilot_role_chats_draft_routes_need_the_profile_scope_and_a_home() {
    #[cfg(unix)]
    let (home, absolute) = (Path::new("/home/u/herder-artifacts/chatgpt-maha-srv/home"), "/srv/drafts");
    #[cfg(windows)]
    let (home, absolute) = (Path::new(r"C:\Users\fixture\herder-home"), r"C:\drafts");
    let with_home = |env: &[(&str, &str)], home: Option<&Path>| InstanceSource {
        instance: "chatgpt-maha-srv".into(),
        ahap_env: env.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect(),
        home: home.map(Path::to_path_buf),
    };
    let default_root = home.join(".local/state/agent-herder/browser-chat-drafts");
    let scoped = [("AHAP_BROWSER_ACCOUNT_SCOPE", SCOPE)];
    let cases: Vec<(Vec<InstanceSource>, &str, Option<DraftRoutes>)> = vec![
        (vec![with_home(&scoped, Some(home))], "maha", Some(DraftRoutes { root: default_root.clone(), scope: SCOPE.into() })),
        (vec![with_home(&scoped, None)], "maha", None),
        (vec![with_home(&[], Some(home))], "maha", None),
        (vec![with_home(&scoped, Some(home))], "missing", None),
        (vec![source("chatgpt-noscope-srv", &[])], "noscope", None),
    ];
    for (sources, profile, expected) in cases {
        assert_eq!(draft_routes(profile, &sources), expected, "profile={profile}");
    }
    let overridden = [("AHAP_BROWSER_ACCOUNT_SCOPE", SCOPE), ("AGENT_HERDER_BROWSER_DRAFT_ROOT", absolute)];
    assert_eq!(
        draft_routes("maha", &[with_home(&overridden, Some(home))]),
        Some(DraftRoutes { root: absolute.into(), scope: SCOPE.into() }),
    );
}

#[test]
#[cfg(unix)]
fn autopilot_role_chats_draft_session_resolves_to_the_route_of_its_draft_record() {
    use rusqlite::{Connection, functions::FunctionFlags};
    let root = private_tempdir();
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

/// The draft record of a bound draft session lives under the instance runner's home (its owner
/// profile `code_home`). The resolver must read it from there, not from herder-http's own HOME,
/// which this test never sets or reads.
#[test]
#[cfg(unix)]
fn autopilot_role_chats_draft_root_is_the_instance_home_not_the_process_home() {
    use rusqlite::{Connection, functions::FunctionFlags};
    let instance_home = private_tempdir();
    let db = instance_home.path().join("state.db");
    drop(Writer::create_file(&db).unwrap());
    let connection = Connection::open(&db).unwrap();
    connection
        .create_scalar_function("herder_writer_version", 0, FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC, |_| Ok(2))
        .unwrap();
    connection.execute_batch(include_str!("../../store/migration_v1_v2.sql")).unwrap();
    connection
        .execute(
            "INSERT INTO session_bindings(session_ref,node_ref,instance_id,native_session_id) VALUES('session:sent','node','profile-1',?1)",
            [format!("chatgpt::draft%3A{DRAFT}")],
        )
        .unwrap();
    drop(connection);
    let runner_root = instance_home.path().join(".local/state/agent-herder/browser-chat-drafts");
    write_draft(&runner_root, DRAFT, "admitted", Some(ROUTE));
    let sources = vec![InstanceSource {
        instance: "chatgpt-maha-srv".into(),
        ahap_env: [("AHAP_BROWSER_ACCOUNT_SCOPE".to_owned(), SCOPE.to_owned())].into(),
        home: Some(instance_home.path().to_path_buf()),
    }];
    let resolver = RegistryRoleChats { db: Some(db), drafts: draft_routes("maha", &sources) };
    assert_eq!(resolver.resolve("session:sent").as_deref(), Some(ROUTE));
}

#[test]
#[cfg(unix)]
fn autopilot_role_chats_sent_draft_route_is_the_chat_the_autopilot_holds() {
    use crate::application::autopilot_hold::{Holds, candidates, holds};
    let drafts = private_tempdir();
    write_draft(drafts.path(), DRAFT, "admitted", Some(ROUTE));
    write_draft(drafts.path(), PENDING_DRAFT, "pending", None);
    let routes = [DraftRoutes { root: drafts.path().to_path_buf(), scope: SCOPE.into() }];
    let held: Holds = vec![("maha".into(), vec![ROUTE.into()])];
    let sent = format!("chatgpt::draft%3A{DRAFT}");
    let route = route_of_draft(&sent, &routes);
    assert_eq!(route.as_deref(), Some(ROUTE), "a sent draft resolves to its route");
    assert!(holds(&held, &candidates("session:worker", Some(&sent), route)), "the watchdog must not continue a held draft");
    let pending = format!("chatgpt::draft%3A{PENDING_DRAFT}");
    let route = route_of_draft(&pending, &routes);
    assert_eq!(route, None, "a draft without a route yet fails open");
    assert!(!holds(&held, &candidates("session:worker", Some(&pending), route)), "an unresolved draft is not held");
}

#[test]
fn autopilot_role_chats_route_is_the_first_valid_route_read() {
    let cases: Vec<(Vec<DraftRead>, Option<&str>)> = vec![
        (vec![], None),
        (vec![DraftRead::NotSent, DraftRead::Missing], None),
        (vec![DraftRead::Unreadable, DraftRead::Route(ROUTE.into())], Some(ROUTE)),
        (vec![DraftRead::Route("not a chat".into()), DraftRead::Route(ROUTE.into())], Some(ROUTE)),
        (vec![DraftRead::Route("not a chat".into())], None),
        (vec![DraftRead::Route(ROUTE.into()), DraftRead::Route("other-chat".into())], Some(ROUTE)),
    ];
    for (reads, expected) in cases {
        assert_eq!(route_from_reads(reads.clone()).as_deref(), expected, "{reads:?}");
    }
}
