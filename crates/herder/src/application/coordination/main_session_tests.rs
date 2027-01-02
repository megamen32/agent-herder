use super::*;
use crate::application::coordination::channel::{address::TERM_MS, fold};
use serde_json::json;

const NOW: i64 = 10 * TERM_MS;
fn row(session: &str, by: By, home: &str) -> SessionRow {
    SessionRow {
        session: session.into(),
        by,
        home: Some(home.into()),
        last_activity: NOW - 1,
        archived: false,
        stopped: false,
        excluded: false,
        owner: None,
    }
}
fn topics(channel: Channel) -> Vec<(String, Channel)> {
    vec![("shop".into(), channel)]
}
fn page(text: &str, at: i64) -> Value {
    json!({"messages":[{"role":"user","text":text,"timestamp":at}]})
}

#[test]
fn candidate_table_excludes_unknown_agents_and_non_project_sessions() {
    let owner = row("session-owner", By::Owner, "shop");
    let mut archived = row("archived", By::Owner, "shop");
    archived.archived = true;
    let mut stopped = row("stopped", By::Owner, "shop");
    stopped.stopped = true;
    let mut child = row("child", By::Owner, "shop");
    child.excluded = true;
    let mut stale = row("stale", By::Owner, "shop");
    stale.last_activity = NOW - TERM_MS;
    let rows = vec![
        owner,
        archived,
        stopped,
        child,
        stale,
        row("agent", By::Agent, "shop"),
        row("unknown", By::Unknown, "shop"),
        row("wrong-home", By::Owner, "other"),
        row("temp", By::Owner, "/tmp/shop"),
    ];
    let result = candidates(&rows, &topics(Channel::default()), NOW);
    assert_eq!(result.len(), 1);
    assert_eq!(result[0].session, "session-owner");
}

#[test]
fn role_transaction_rechecks_holder_and_releases_without_waking() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let path = store.topic_path("shop").unwrap();
    let rows = vec![row("session-a", By::Owner, "shop")];
    let snapshot = candidates(&rows, &topics(Channel::default()), NOW);
    // A competing holder arrived after the snapshot was read.
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, format!(r#"{{"type":"address","from":"other","name":"coordinator","kind":"role","holder":"other","untilMs":{},"atMs":{}}}"#, NOW+TERM_MS, NOW)).unwrap();
    assert_eq!(
        apply(&store, "shop", &snapshot, NOW, "fixture", "m-test").unwrap(),
        Decision::Keep
    );
    assert_eq!(
        store.read(&path).unwrap().addresses["coordinator"]
            .holder
            .as_deref(),
        Some("other")
    );

    // An expired holder may be replaced; existing mailbox routing resolves
    // the exact session, without a post that starts a turn.
    std::fs::write(&path, format!(r#"{{"type":"address","from":"other","name":"coordinator","kind":"role","holder":"other","untilMs":{},"atMs":{}}}"#, NOW-1, NOW-TERM_MS)).unwrap();
    assert!(matches!(
        apply(&store, "shop", &snapshot, NOW, "fixture", "m-test").unwrap(),
        Decision::Assign { .. }
    ));
    let channel = store.read(&path).unwrap();
    let role = &channel.addresses["coordinator"];
    let holder = role.holder.clone().unwrap();
    assert_eq!(
        channel.members[&holder].session.as_deref(),
        Some("session-a")
    );
    assert_eq!(role.via.as_deref(), Some("herder"));
    assert!(channel.posts.is_empty());
    assert!(crate::application::coordination::channel::due_wakes(&channel, NOW).is_empty());
    let release = format!(
        r#"{{"type":"address","from":"{holder}","name":"coordinator","kind":"role","atMs":{}}}"#,
        NOW + 1
    );
    let channel = fold(&format!(
        "{}\n{release}",
        std::fs::read_to_string(&path).unwrap()
    ));
    assert_eq!(decide(&channel, &snapshot, NOW + 2), Decision::Keep);
}

#[test]
fn owner_message_rank_and_override_require_real_new_owner_text() {
    let mut a = row("session-a", By::Owner, "shop");
    let mut b = row("session-b", By::Owner, "shop");
    a.owner = owner_activity(&page("hello", NOW - 3));
    b.owner = owner_activity(&page(
        "Mail in herder (пастух), topic shop, for test:\n> /main",
        NOW - 1,
    ));
    let live = fold(&format!(
        r#"{{"type":"address","from":"other","name":"coordinator","kind":"role","holder":"other","untilMs":{},"atMs":{}}}"#,
        NOW + TERM_MS,
        NOW - 10
    ));
    let candidates_for = |rows: &[SessionRow]| candidates(rows, &topics(live.clone()), NOW);
    assert_eq!(
        decide(&live, &candidates_for(&[a.clone(), b.clone()]), NOW),
        Decision::Keep
    );
    b.owner = owner_activity(&page("/main please", NOW - 1));
    assert!(
        matches!(decide(&live, &candidates_for(&[a,b]), NOW), Decision::Assign { session, explicit: true, .. } if session == "session-b")
    );
}

#[test]
fn incomplete_coverage_blocks_automatic_choice_but_not_explicit_owner_or_live_holder() {
    let mut a = row("session-a", By::Owner, "shop");
    let empty = Channel::default();
    let candidates_a = candidates(&[a.clone()], &topics(empty.clone()), NOW);
    assert_eq!(
        decide_with_coverage(&empty, &candidates_a, NOW, false),
        Decision::Keep
    );
    a.owner = owner_activity(&page("/main", NOW - 1));
    let live = fold(&format!(
        r#"{{"type":"address","from":"other","name":"coordinator","kind":"role","holder":"other","untilMs":{},"atMs":{}}}"#,
        NOW + TERM_MS,
        NOW - 10
    ));
    let explicit = candidates(&[a], &topics(live.clone()), NOW);
    assert!(matches!(
        decide_with_coverage(&live, &explicit, NOW, false),
        Decision::Assign { explicit: true, .. }
    ));
    let channel = fold(&format!(
        r#"{{"type":"join","from":"other","session":"session-holder"}}
{{"type":"address","from":"other","name":"coordinator","kind":"role","holder":"other","untilMs":{},"atMs":{}}}"#,
        NOW + 1000,
        NOW - 10
    ));
    let holder = candidates(
        &[row("session-holder", By::Owner, "shop")],
        &topics(channel.clone()),
        NOW,
    );
    assert_eq!(
        decide_with_coverage(&channel, &holder, NOW, false),
        Decision::Renew {
            member: "other".into()
        }
    );
}

#[test]
fn runtime_settings_default_on_and_allow_project_opt_out() {
    for (mail, active, shopping) in [
        (json!(null), true, true),
        (json!({}), true, true),
        (json!({"main_session":{}}), true, true),
        (json!({"main_session":{"off":["shop"]}}), true, false),
        (
            json!({"main_session":{"on":true,"off":["elsewhere"]}}),
            true,
            true,
        ),
        (json!({"main_session":{"on":false}}), false, false),
    ] {
        let settings = Settings::from_document(&json!({"mail":mail}));
        assert_eq!(settings.active(), active, "{mail}");
        assert_eq!(settings.enabled("shop"), shopping, "{mail}");
    }
}

#[test]
fn ranking_uses_actual_owner_words_not_activity_or_delivered_letters() {
    let empty = Channel::default();
    let mut a = row("session-a", By::Owner, "shop");
    let mut b = row("session-b", By::Owner, "shop");
    a.owner = owner_activity(&page("owner text", NOW - 10));
    for (text, expected) in [
        ("other owner text", "session-b"),
        (
            "Mail in herder (пастух), topic shop:\\n> /main",
            "session-a",
        ),
    ] {
        b.owner = owner_activity(&page(text, NOW - 5));
        let options = candidates(&[a.clone(), b.clone()], &topics(empty.clone()), NOW);
        assert!(matches!(decide(&empty, &options, NOW),
            Decision::Assign { session, explicit: false, reason: "latest_owner_message", .. } if session == expected));
    }
}

#[test]
fn pure_transaction_table_covers_keep_renew_and_assign_without_io() {
    let candidate = Candidate {
        session: "session-a".into(),
        topic: "shop".into(),
        last_activity: NOW - 1,
        owner: None,
    };
    let keep = transaction(&Channel::default(), "shop", &[], NOW, "test", "id", true);
    assert_eq!(keep.result, Decision::Keep);
    assert!(keep.line.is_none(), "keeping a role writes nothing");

    let member = format!("main-{}", key_hash("session-a"));
    let live = fold(&format!(
        r#"{{"type":"join","from":"{member}","session":"session-a","at":"test"}}
{{"type":"address","from":"{member}","name":"coordinator","kind":"role","holder":"{member}","untilMs":{},"atMs":{}}}"#,
        NOW + 1000, // A live lease already inside its renewal window.
        NOW - 10
    ));
    let renewed = transaction(&live, "shop", &[candidate.clone()], NOW, "test", "id", true);
    assert_eq!(
        renewed.result,
        Decision::Renew {
            member: member.clone()
        }
    );
    assert!(renewed
        .line
        .as_deref()
        .is_some_and(|line| line.contains("session_activity")));

    let assigned = transaction(
        &Channel::default(),
        "shop",
        &[candidate],
        NOW,
        "test",
        "id",
        true,
    );
    assert!(matches!(
        assigned.result,
        Decision::Assign { ref session, explicit: false, reason: "only_active_owner_session", .. }
            if session == "session-a"
    ));
    assert!(
        assigned.line.is_some(),
        "assignment returns its write without touching storage"
    );
}
