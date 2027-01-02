//! A running multi-owner process takes one more owner through `LiveOwners::add`,
//! without a restart: the readers see it, a duplicate is refused and changes nothing.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{
    application::{coordination::{channel::Waits, mailbox::Context, mailbox_cold}, target_gate::acquire_pinned},
    store::Writer,
};
use herder_http::mailbox::Owners;
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::json;
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Arc,
};

/// One AHAP owner profile of the shared authority, named by its instance.
fn owner_profile(root: &Path, db: &Path, gate: &Path, kind: &str, instance: &str) -> PathBuf {
    let profile = root.join(format!("{instance}.json"));
    let cfg = json!({
        "database": db, "gate": gate, "generation": "generation",
        "owner": {
            "kind": kind, "principal": "test-owner", "node": "http-node", "instance": instance,
            "code_home": root, "cwd": root,
            "executable": fs::canonicalize("/usr/bin/python3").unwrap(),
            "ahap_script": root.join("adapter.py"),
            "ahap_env": if kind == "chatgpt" { json!({"AHAP_BROWSER_PAGE_ID": instance}) } else { json!({}) }
        }
    });
    fs::write(&profile, cfg.to_string()).unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o600)).unwrap();
    profile
}

/// An empty authority with this adapter: its folder, database and gate.
fn authority(adapter: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
    let root = tempfile::Builder::new()
        .prefix("herder-live-owners-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let db = root.path().join("state.db");
    drop(Writer::create_file(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    for (version, sql) in [
        (1, include_str!("../../herder/src/store/migration_v1_v2.sql")),
        (2, include_str!("../../herder/src/store/migration_v2_v3.sql")),
    ] {
        conn.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            move |_| Ok(version),
        )
        .unwrap();
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);
    let gate = root.path().join("gate");
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&gate)
        .unwrap();
    let meta = file.metadata().unwrap();
    let pin = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
    let mut writer = Writer::open_file(&db).unwrap();
    writer
        .initialize_fresh_stop_authority(&pin, "generation", "fixture")
        .unwrap();
    writer.migrate_search_v4(&pin).unwrap();
    drop(pin);
    fs::write(root.path().join("adapter.py"), adapter).unwrap();
    (root, db, gate)
}

#[tokio::test]
async fn owner_added_to_a_running_process_is_read_without_restart() {
    let (root, db, gate) = authority(include_str!("fixtures/adapter.py"));
    let open = |instance: &str| {
        let profile = owner_profile(root.path(), &db, &gate, "chatgpt", instance);
        herder::local_owner::scoped_profile::open_http_owner(&profile).unwrap()
    };

    let live = herder::local_owner::owner_multi::build_http(vec![open("first"), open("second")])
        .await
        .unwrap();
    let instances = |live: &herder::local_owner::owner_multi::LiveOwners| {
        live.readers().into_iter().map(|reader| reader.1).collect::<Vec<_>>()
    };
    assert_eq!(instances(&live), ["first", "second"]);

    live.add(open("third")).await.unwrap();
    assert_eq!(instances(&live), ["first", "second", "third"]);

    // A duplicate instance is refused, and the set stays as it was.
    assert!(live.add(open("second")).await.is_err());
    assert_eq!(instances(&live), ["first", "second", "third"]);
}

/// Serves one claude.ai session, long quiet.
const CLAUDE_WEB: &str = r#"import json,sys
session={'id':'session_01ab','harness':'claude','status':'idle','title':'quiet','cwd':'/tmp','model':'claude-opus-5-6',
 'lastActivity':'2026-11-29T10:00:00Z','meta':{'nativeStateObserved':True}}
for line in sys.stdin:
 r=json.loads(line);m=r['method']
 if m=='initialize':v={'harness':'claude','capabilities':{'methods':['init','listSessions','getSession','getSessionMessages','sendMessage'],'deliveryModes':['queue']}}
 elif m=='init':v=None
 elif m=='getSession':v=session
 elif m=='listSessions':v=[session]
 elif m=='getSessionMessages':v=[{'id':'m1','role':'assistant','text':'Answer t#1: yes','timestamp':session['lastActivity']}]
 else:raise Exception(m)
 print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#;

/// Mail members name a claude.ai chat `claude-web:session_…`. Letters go there
/// as they are, but its state and texts are read under herder's own reference.
#[tokio::test(flavor = "multi_thread")]
async fn a_claude_web_address_of_a_mail_member_can_be_read() {
    let (root, db, gate) = authority(CLAUDE_WEB);
    let profile = owner_profile(root.path(), &db, &gate, "claude", "claude-web");
    let owner = herder::local_owner::scoped_profile::open_http_owner(&profile).unwrap();
    let live = Arc::new(herder::local_owner::owner_multi::build_http(vec![owner]).await.unwrap());
    let own = live.readers().remove(0);
    let owners = Arc::new(Owners::new((&own.0, &own.1, &own.2, Arc::new(own.3.clone()).into()), Arc::new(move || live.readers())));

    let address = "claude-web:session_01ab";
    let status = owners.clone().read("session_status", address, json!({})).await.expect("a state");
    assert_eq!((&status["status"], &status["model"]), (&json!("idle"), &json!("claude-opus-5-6")), "{status}");
    let now = Context::now("test".into()).unwrap().now_ms;
    let plan = Waits { since_ms: now, news: false, gathered_ms: None };
    assert!(mailbox_cold::parse(&json!({})).0.holds(Some(&status), plan, now), "a plan waits for this chat: {status}");
    let page = owners.read("session_messages", address, json!({})).await.expect("texts");
    assert_eq!(page["page"]["messages"][0]["text"], "Answer t#1: yes", "{page}");
}

/// A letter handed to a fresh chat opens it under the old one, and the old one
/// is named the way a mail member names it.
#[tokio::test(flavor = "multi_thread")]
async fn a_fresh_chat_opens_under_a_claude_web_address_of_a_mail_member() {
    let adapter = CLAUDE_WEB
        .replace("'sendMessage'],", "'sendMessage','createSession'],'createFromSession':True,")
        .replace("else:raise Exception(m)", "elif m=='createSession':v={'id':'session_02new','hostId':'claude-web'}\n else:raise Exception(m)");
    let (root, db, gate) = authority(&adapter);
    let profile = owner_profile(root.path(), &db, &gate, "claude", "claude-web");
    let owner = herder::local_owner::scoped_profile::open_http_owner(&profile).unwrap();
    let live = Arc::new(herder::local_owner::owner_multi::build_http(vec![owner]).await.unwrap());
    let own = live.readers().remove(0);
    let owners = Owners::new((&own.0, &own.1, &own.2, Arc::new(own.3.clone()).into()), Arc::new(move || live.readers()));

    let args = json!({"parent":"claude-web:session_01ab","request_key":"mail-fresh","prompt":"Act","on_complete":"none"});
    let made = owners.create_child(args).await.expect("the chat is known");
    assert_eq!(made["create"]["effect"], "confirmed", "{made}");
}

/// Real HTTP mailbox and real scopes, with a synthetic AHAP peer that records
/// any attempted send. A fresh role is visible after one deterministic sweep.
#[tokio::test(flavor = "multi_thread")]
async fn main_session_sweep_gives_one_owner_chat_the_role_without_a_turn() {
    use herder::application::coordination::{channel_store::ChannelStore, mailbox};
    use herder::mcp::catalog;

    let ctx = Context::now("test".into()).unwrap();
    let adapter = CLAUDE_WEB
        .replace("2026-11-29T10:00:00Z", &ctx.at)
        .replace("for line in sys.stdin:", "from pathlib import Path\nfor line in sys.stdin:")
        .replace(
            "elif m=='getSessionMessages':v=[{'id':'m1','role':'assistant','text':'Answer t#1: yes','timestamp':session['lastActivity']}]",
            "elif m=='getSessionMessages':\n  Path('transcript-read').touch()\n  v=[{'id':'m1','role':'user','text':Path('owner-message').read_text(),'timestamp':session['lastActivity']}]",
        )
        .replace(
            "else:raise Exception(m)",
            "elif m=='sendMessage':\n  Path('unexpected-send').touch()\n  raise Exception('sweep must not start a turn')\n else:raise Exception(m)",
        );
    let (root, db, gate) = authority(&adapter);
    let primary = root.path();
    let competing = primary.join("competing");
    fs::create_dir(&competing).unwrap();
    fs::set_permissions(&competing, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(
        competing.join("adapter.py"),
        CLAUDE_WEB
            .replace("session_01ab", "session_02ab")
            .replace(
                "for line in sys.stdin:",
                "from pathlib import Path\nfor line in sys.stdin:",
            )
            .replace(
                "elif m=='listSessions':v=[session]",
                "elif m=='listSessions':v=[session] if Path('full-inventory').exists() else []",
            ),
    )
    .unwrap();
    let full_inventory = competing.join("full-inventory");
    fs::write(&full_inventory, "").unwrap();
    let open = |folder: &Path, instance: &str| {
        let profile = owner_profile(folder, &db, &gate, "claude", instance);
        herder::local_owner::scoped_profile::open_http_owner(&profile).unwrap()
    };
    let live = Arc::new(
        herder::local_owner::owner_multi::build_http(vec![
            open(primary, "claude-web"),
            open(&competing, "claude-fixture-competing"),
        ])
        .await
        .unwrap(),
    );
    let find_reader = |instance: &str| {
        live.readers()
            .into_iter()
            .find(|row| row.1 == instance)
            .unwrap()
    };
    let own = find_reader("claude-web");
    let other_owner = find_reader("claude-fixture-competing");
    let topic = "main-session-fixture";
    let args = json!({
        "instance_ref":own.1,"native_session_id":"session_01ab","request_key":"main-fixture",
        "workspace":{"node_ref":own.0,"path":"/work/main-session-fixture","project_ref":topic}
    });
    let other = json!({
        "instance_ref":other_owner.1,"native_session_id":"session_02ab","request_key":"main-fixture-other"
    });
    let other = other_owner
        .3
        .panel_call(catalog::dispatch("session_register", other).unwrap())
        .await
        .unwrap();
    assert_ne!(other.is_error, Some(true), "{:?}", other.structured_content);
    let answer = own
        .3
        .panel_call(catalog::dispatch("session_register", args).ok().unwrap())
        .await
        .unwrap();
    assert_ne!(
        answer.is_error,
        Some(true),
        "{:?}",
        answer.structured_content
    );
    let registered = answer.structured_content.unwrap()["session_ref"]
        .as_str()
        .unwrap()
        .to_owned();
    let home_session = registered.clone();
    let owners = Owners::new(
        (&own.0, &own.1, &own.2, Arc::new(own.3.clone()).into()),
        Arc::new(move || live.readers()),
    )
    .with_started_by_labels(Arc::new(move |mut rows| {
        let session = home_session.clone();
        Box::pin(async move {
            for row in &mut rows {
                if row["session_ref"].as_str() == Some(session.as_str()) {
                    row["startedBy"] = json!({"by":"owner","reason":"owner_choice"});
                }
            }
            rows
        })
    }));
    let new_topic = |folder| {
        let store = ChannelStore::new(root.path().join(folder));
        mailbox::call(
            &store,
            "mailbox_join",
            json!({"topic":topic,"me":"fixture"}),
            &ctx,
        )
        .unwrap();
        store
    };
    let store = new_topic("channels");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let router = herder_http::mailbox::router(store.clone());
    let http = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    // Complete coverage and a sole candidate need no transcript read.
    owners.sweep_main_sessions(&store).await;
    assert!(!primary.join("transcript-read").exists());
    let path = store.topic_path(topic).unwrap();
    let channel = store.read(&path).unwrap();
    let role = &channel.addresses["coordinator"];
    let member = &channel.members[role.holder.as_ref().unwrap()];
    assert_eq!(member.session.as_deref(), Some(registered.as_str()));
    assert_eq!(role.reason.as_deref(), Some("only_active_owner_session"));
    assert!(channel.posts.is_empty());
    assert!(herder::application::coordination::channel::due_wakes(
        &channel,
        ctx.now_ms + 21_600_000
    )
    .is_empty());
    assert!(!root.path().join("unexpected-send").exists());

    // Another source hides one registered row. The visible owner on the
    // healthy source is not automatically chosen, even if a letter says /main.
    let partial = new_topic("partial-channels");
    let partial_path = partial.topic_path(topic).unwrap();
    fs::remove_file(full_inventory).unwrap();
    let owner_message = primary.join("owner-message");
    fs::write(
        &owner_message,
        "Mail in herder (пастух), topic main-session-fixture, for fixture:\n\n#1 from other\n> /main",
    )
    .unwrap();
    owners.sweep_main_sessions(&partial).await;
    assert!(primary.join("transcript-read").exists());
    let channel = partial.read(&partial_path).unwrap();
    assert!(channel
        .addresses
        .get("coordinator")
        .is_none_or(|role| role.holder.is_none()));
    assert!(channel.posts.is_empty());

    // The owner's command, unlike the letter, works without complete coverage.
    fs::write(&owner_message, "/main please").unwrap();
    owners.sweep_main_sessions(&partial).await;
    let channel = partial.read(&partial_path).unwrap();
    let role = &channel.addresses["coordinator"];
    let member = &channel.members[role.holder.as_ref().unwrap()];
    assert_eq!(member.session.as_deref(), Some(registered.as_str()));
    assert_eq!(role.reason.as_deref(), Some("owner_main"));
    assert!(channel.posts.is_empty());
    assert!(!primary.join("unexpected-send").exists());

    let share = mailbox::call(&store, "mailbox_share", json!({"topic":topic}), &ctx).unwrap();
    let link = share["link"].as_str().expect("public topic link");
    let path = reqwest::Url::parse(link).unwrap();
    let reply = reqwest::get(format!(
        "{base}{}?{}",
        path.path(),
        path.query().unwrap_or_default()
    ))
    .await
    .unwrap();
    assert!(reply.status().is_success());
    http.abort();
}
