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
    const SECOND_PROCESS: &str = "HERDER_TEST_SECOND_SERVING_PROFILE";
    if let Some(profile) = std::env::var_os(SECOND_PROCESS) {
        let owner = herder::local_owner::scoped_profile::open_http_owner(Path::new(&profile))
            .unwrap();
        let error = herder::local_owner::owner_multi::build_http(vec![owner])
            .await
            .err()
            .expect("second serving process admitted the same authority");
        assert!(
            error.to_string().contains("Another herder owns the authority"),
            "{error}"
        );

        // The same refused profile must not abort an unrelated healthy
        // authority in the second process, or become a serving owner there.
        let (root, db, gate) = authority(include_str!("fixtures/adapter.py"));
        let healthy = |instance: &str| {
            let path = owner_profile(root.path(), &db, &gate, "chatgpt", instance);
            herder::local_owner::scoped_profile::open_http_owner(&path).unwrap()
        };
        let blocked = || {
            herder::local_owner::scoped_profile::open_http_owner(Path::new(&profile))
                .unwrap()
        };
        let live = herder::local_owner::owner_multi::build_http(vec![
            blocked(),
            healthy("independent"),
        ])
        .await
        .expect("a refused authority must not stop an independent owner");
        let instances = || {
            live.readers().into_iter().map(|reader| reader.1).collect::<Vec<_>>()
        };
        assert_eq!(instances(), ["independent"]);
        let _primary = live.primary();
        assert!(live.add(blocked()).await.is_err());
        assert_eq!(instances(), ["independent"]);
        live.add(healthy("independent-added")).await.unwrap();
        assert_eq!(instances(), ["independent", "independent-added"]);
        return;
    }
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

    let second_process = owner_profile(root.path(), &db, &gate, "chatgpt", "second-process");
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "owner_added_to_a_running_process_is_read_without_restart",
            "--nocapture",
        ])
        .env(SECOND_PROCESS, second_process)
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "second process: {stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );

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
