//! An event is a shared item that others follow: whoever does the work closes
//! it once and need not know whom that concerns.
#![cfg(unix)]

use herder::application::coordination::{
    channel_store::ChannelStore,
    mailbox::{self, Context},
};
use herder_http::mailbox::Waker;
use serde_json::{Value, json};

/// The sessions that got a notice in one round, with its text, in order.
async fn woken(store: &ChannelStore) -> Vec<(String, String)> {
    let sent = std::sync::Mutex::new(Vec::new());
    let deliver = |args: Value| {
        let text = |name: &str| args[name].as_str().unwrap().to_owned();
        sent.lock().unwrap().push((text("session_ref"), text("message")));
        async { Ok(()) }
    };
    let mut waker = Waker::default();
    waker.round(store, true, deliver).await.unwrap();
    while waker.settle(store).await.unwrap() {}
    let mut sent = sent.into_inner().unwrap();
    sent.sort();
    sent
}

fn sessions(sent: &[(String, String)]) -> Vec<&str> {
    sent.iter().map(|(session, _)| session.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn one_close_wakes_everyone_who_follows_the_work() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let set = |args: Value| {
        let mut call = json!({"topic": "agents", "id": "server-44-repair"});
        call.as_object_mut().unwrap().extend(args.as_object().unwrap().clone());
        mailbox::call(&store, "goal_set", call, &context).unwrap()
    };
    for me in ["fixer", "site", "vpn", "bystander", "late"] {
        let join = json!({"topic": "agents", "me": me, "session": format!("session:{me}")});
        mailbox::call(&store, "mailbox_join", join, &context).unwrap();
    }

    // Whoever waits makes the event; the one at work learns how to fire it.
    let made = set(json!({"me": "site", "text": "server-44 is repaired", "assignee": "fixer", "follow": true}));
    assert_eq!((&made["task"]["standing"], &made["asked"]), (&"held".into(), &"fixer".into()), "{made}");
    assert_eq!(made["wake"]["on"], true, "{made}");
    // The second one says the same in other words: one event, its worker stays.
    let joined = set(json!({"me": "vpn", "text": "44 works again", "follow": true}));
    assert_eq!(joined["task"]["followers"], json!(["site", "vpn"]), "{joined}");
    assert_eq!((&joined["task"]["text"], &joined["task"]["assignee"]), (&"server-44 is repaired".into(), &"fixer".into()));
    assert_eq!(set(json!({"me": "vpn", "follow": true}))["changed"], false);
    let sent = woken(&store).await;
    assert_eq!(sessions(&sent), ["session:fixer"], "{sent:?}");
    assert!(sent[0].1.contains(r#""state":"done""#) && sent[0].1.contains("server-44 is repaired"), "{sent:?}");

    // Silent progress, then a part that others can use already.
    set(json!({"me": "fixer", "todos": [{"text": "disk"}]}));
    assert!(woken(&store).await.is_empty(), "todos wake nobody");
    let part = set(json!({"me": "fixer", "note": "VPN may start, the site not yet"}));
    assert_eq!(part["told"], json!(["site", "vpn"]), "{part}");
    let sent = woken(&store).await;
    assert_eq!(sessions(&sent), ["session:site", "session:vpn"]);
    assert!(sent[0].1.contains("VPN may start"), "{sent:?}");

    set(json!({"me": "vpn", "follow": false}));
    let over = set(json!({"me": "fixer", "state": "done", "note": "all volumes healthy"}));
    assert_eq!(over["told"], json!(["site"]), "{over}");
    let sent = woken(&store).await;
    assert_eq!(sessions(&sent), ["session:site"], "one notice, not one as author and one as follower");
    assert!(sent[0].1.contains("all volumes healthy"), "{sent:?}");
    assert!(woken(&store).await.is_empty(), "it fires once");

    // Too late to be woken: the news is in the answer.
    let late = set(json!({"me": "late", "text": "server-44 is repaired", "follow": true}));
    assert_eq!((&late["changed"], &late["task"]["state"]), (&false.into(), &"done".into()), "{late}");
    assert_eq!(late["task"]["note"], "all volumes healthy");
    assert!(late["hint"].as_str().unwrap().contains("already over"), "{late}");
}

/// Whoever follows is bound to the session it calls from, but an address that
/// is known already does not move, and a refused call binds nobody.
#[test]
fn a_follower_that_never_joined_can_be_woken() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let from = |session: &str| Context { session: Some(session.into()), ..Context::now("mcp:test".into()).unwrap() };
    let follow = |session: &str, id: &str, text: Option<&str>| {
        let call = json!({"topic": "agents", "me": "new", "id": id, "text": text, "follow": true});
        mailbox::call(&store, "goal_set", call, &from(session))
    };
    assert_eq!(follow("session:other", "e", None), Err("task_not_found"));
    let made = follow("session:new", "e", Some("44 is up")).unwrap();
    assert_eq!(made["wake"], json!({"on": true, "session": "session:new"}), "{made}");
    assert_eq!(follow("session:other", "e", None).unwrap()["wake"]["session"], "session:new");
}

/// A chat that was connected before `follow` existed does not know its type and
/// sends the word; the session it names in the call is the one to wake.
#[test]
fn a_first_call_from_a_chat_with_an_old_tool_list_is_enough() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path());
    let context = Context::now("mcp:test".into()).unwrap();
    let follow = |session: &str, follow: &str| {
        let call = json!({"topic": "agents", "me": "new", "id": "e", "text": "44 is up", "session": session, "follow": follow});
        mailbox::call(&store, "goal_set", call, &context)
    };
    let made = follow("session:new", "true").unwrap();
    assert_eq!(made["wake"], json!({"on": true, "session": "session:new"}), "{made}");
    assert_eq!(follow("session:other", "true").unwrap()["wake"]["session"], "session:new", "a known address stays");
    assert_eq!(follow("session:new", "false").unwrap()["task"]["followers"], Value::Null);
    assert_eq!(follow("session:new", "perhaps"), Err("invalid_arguments"));
}
