//! The mail border of a project with bans at the outer boundary: a letter of
//! its agent to a member on a forbidden or unknown account or model is not
//! written and asks for the owner's words.
use super::*;
use crate::auth::identity::{PrincipalId, VerifiedPrincipal};
use herder::application::coordination::{channel::fold, worker_models};

/// `films` bans the maha account and Claude models; `free` bans nothing.
fn settings() -> Value {
    json!({
        "accountPlaces": {"gpt/maha": ["astra-maha"], "gpt/pro100": ["astra-pro100"], "claude/own": ["sonnet-own"]},
        "places": {
            "GPT Astra": {"members": ["astra-pro100", "astra-maha"]},
            "Claude Sonnet": {"members": ["sonnet-own"]},
        },
        "projects": {
            "films": {"folder": "/srv/films", "exceptAccounts": ["gpt/maha"], "without": ["Claude"]},
            "free": {"folder": "/srv/free"},
        },
    })
}

struct Mail {
    _dir: tempfile::TempDir,
    store: ChannelStore,
}

fn mail(settings: Value) -> Mail {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("mail"));
    std::fs::create_dir_all(store.root()).unwrap();
    std::fs::write(store.root().join("worker-models.json"), settings.to_string()).unwrap();
    for me in ["astra-pro100", "astra-maha", "sonnet-own", "stranger"] {
        let session = (me == "stranger").then_some("claude-web:session_1");
        let join = json!({"topic": "films", "me": me, "session": session});
        mailbox::call(&store, "mailbox_join", join, &mailbox::Context::now("test".into()).unwrap()).unwrap();
    }
    Mail { _dir: dir, store }
}

/// The call of an agent through MCP, as `Mounted` makes it.
fn call(store: &ChannelStore, name: &str, args: Value) -> Value {
    let coordinator = OwnerCoordination {
        jobs: None,
        registry: DependencyRegistry::new(),
        store: None,
        channels: Some(store.clone()),
        local_host: "test".into(),
        project: None,
        home: None,
    };
    let identity = ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("agent".into()) }), None);
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap()
        .block_on(coordinator.mailbox(&identity, name, args))
        .unwrap()
        .structured_content
        .unwrap()
}

fn letter(to: &str) -> Value {
    json!({"topic": "films", "me": "worker", "text": "the list is ready", "to": [to], "cwd": "/srv/films/src", "nonce": "n1"})
}

fn posts(store: &ChannelStore, from: &str) -> Vec<String> {
    let path = store.topic_path("films").unwrap();
    fold(&std::fs::read_to_string(path).unwrap()).posts.into_iter().filter(|post| post.from == from).map(|post| post.text).collect()
}

#[test]
fn a_letter_to_a_forbidden_account_is_not_sent_and_asks_for_the_owner() {
    let mail = mail(settings());
    let answer = call(&mail.store, "mailbox_post", letter("astra-maha"));
    assert_eq!((answer["sent"].as_bool(), answer["code"].as_str()), (Some(false), Some("owner_consent_needed")), "{answer}");
    assert_eq!(answer["refused"][0]["to"], "astra-maha", "{answer}");
    assert!(answer["refused"][0]["reason"].as_str().unwrap().contains("gpt maha"), "{answer}");
    assert!(answer["message"].as_str().unwrap().contains("ownerSaid"), "{answer}");
    assert!(posts(&mail.store, "worker").is_empty(), "the letter was written all the same");
}

#[test]
fn allowed_accounts_arrive_and_the_same_model_on_a_forbidden_one_does_not() {
    let mail = mail(settings());
    let answer = call(&mail.store, "mailbox_post", letter("astra-pro100"));
    assert_ne!(answer["code"], "owner_consent_needed", "{answer}");
    assert_eq!(posts(&mail.store, "worker"), ["the list is ready"]);
    let refused = call(&mail.store, "mailbox_post", letter("astra-maha"));
    assert_eq!(refused["code"], "owner_consent_needed", "{refused}");
    assert_eq!(posts(&mail.store, "worker").len(), 1, "a second letter was written");
}

#[test]
fn a_forbidden_model_is_not_sent_and_the_owners_words_let_it_go() {
    let mail = mail(settings());
    let refused = call(&mail.store, "mailbox_post", letter("sonnet-own"));
    assert_eq!(refused["code"], "owner_consent_needed", "{refused}");
    assert!(refused["refused"][0]["reason"].as_str().unwrap().contains("Claude Sonnet"), "{refused}");
    assert!(posts(&mail.store, "worker").is_empty());
    let mut with_owner = letter("sonnet-own");
    with_owner["ownerSaid"] = json!("можно");
    let answer = call(&mail.store, "mailbox_post", with_owner);
    assert_ne!(answer["code"], "owner_consent_needed", "{answer}");
    let written = posts(&mail.store, "worker");
    assert_eq!(written.len(), 1);
    assert!(written[0].contains("«можно»"), "the owner's words stay with the letter: {written:?}");
}

#[test]
fn an_unknown_account_or_model_is_not_sent_and_logged() {
    let mail = mail(settings());
    let refused = call(&mail.store, "mailbox_post", letter("stranger"));
    assert_eq!(refused["code"], "owner_consent_needed", "{refused}");
    assert!(refused["refused"][0]["reason"].as_str().unwrap().contains("does not know"), "{refused}");
    assert!(posts(&mail.store, "worker").is_empty());
    let log = std::fs::read_to_string(mail.store.root().join("mail-border.jsonl")).unwrap();
    assert_eq!(log.lines().count(), 1, "{log}");
    let line: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!((line["member"].as_str(), line["harness"].as_str(), line["session"].as_str()), (Some("stranger"), Some("claude-web"), Some("claude-web:session_1")), "{line}");
    assert_eq!(line["missing"], json!(["account", "model"]), "{line}");
}

#[test]
fn of_several_recipients_the_allowed_ones_get_it_and_the_answer_names_the_others() {
    let mail = mail(settings());
    let mut both = letter("astra-pro100");
    both["to"] = json!(["astra-pro100", "astra-maha"]);
    let answer = call(&mail.store, "mailbox_post", both);
    assert_eq!(answer["refused"][0]["to"], "astra-maha", "{answer}");
    assert_eq!(answer["post"]["to"], json!(["astra-pro100"]), "{answer}");
    assert_eq!(posts(&mail.store, "worker").len(), 1);
}

/// A `to` that reaches no member now is nobody's to hold: it waits for whoever joins later.
#[test]
fn a_to_that_reaches_no_member_now_is_left_for_whoever_joins_later() {
    let mail = mail(settings());
    let mut both = letter("astra-pro100");
    both["to"] = json!(["later-worker", "astra-maha"]);
    let answer = call(&mail.store, "mailbox_post", both);
    assert_eq!((answer["refused"][0]["to"].as_str(), answer["post"]["to"].clone()), (Some("astra-maha"), json!(["later-worker"])), "{answer}");
    assert_eq!(posts(&mail.store, "worker").len(), 1);
}

/// A reply with an empty `to` wakes only the author of the letter it answers, so he is judged;
/// named beside others, the author gets nothing of it and is not.
#[test]
fn a_reply_that_names_nobody_wakes_only_its_author_so_he_is_judged() {
    let mail = mail(settings());
    let asked = json!({"topic": "films", "me": "stranger", "text": "is the list ready?"});
    mailbox::call(&mail.store, "mailbox_post", asked, &mailbox::Context::now("test".into()).unwrap()).unwrap();
    let written = fold(&std::fs::read_to_string(mail.store.topic_path("films").unwrap()).unwrap()).posts;
    let mut reply = json!({"topic": "films", "me": "worker", "cwd": "/srv/films/src", "text": "yes", "replyTo": written[0].seq});
    let answer = call(&mail.store, "mailbox_post", reply.clone());
    assert_eq!((answer["code"].as_str(), answer["refused"][0]["to"].as_str()), (Some("owner_consent_needed"), Some("stranger")), "{answer}");
    assert!(posts(&mail.store, "worker").is_empty());
    reply["to"] = json!(["astra-pro100"]);
    assert_ne!(call(&mail.store, "mailbox_post", reply)["code"], "owner_consent_needed");
    assert_eq!(posts(&mail.store, "worker").len(), 1);
}

#[test]
fn a_project_without_bans_is_unchanged_and_the_switch_needs_no_restart() {
    let free = mail(settings());
    let mut from_free = letter("stranger");
    from_free["cwd"] = json!("/srv/free/src");
    let answer = call(&free.store, "mailbox_post", from_free);
    assert_ne!(answer["code"], "owner_consent_needed", "{answer}");
    assert_eq!(posts(&free.store, "worker").len(), 1);

    let mut off = settings();
    off["mailAsksOwner"] = json!(false);
    let off = mail(off);
    let answer = call(&off.store, "mailbox_post", letter("stranger"));
    assert_ne!(answer["code"], "owner_consent_needed", "{answer}");
    assert_eq!(posts(&off.store, "worker").len(), 1, "off for all");

    let mut one = settings();
    one["projects"]["films"]["mailAsksOwner"] = json!(false);
    let one = mail(one);
    let answer = call(&one.store, "mailbox_post", letter("astra-maha"));
    assert_ne!(answer["code"], "owner_consent_needed", "{answer}");
    assert_eq!(posts(&one.store, "worker").len(), 1, "off for one project");
    let file = one.store.root().join("worker-models.json");
    let mut kept: Value = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    kept["projects"]["films"]["mailAsksOwner"] = json!(true);
    std::fs::write(&file, kept.to_string()).unwrap();
    let answer = call(&one.store, "mailbox_post", letter("astra-maha"));
    assert_eq!(answer["code"], "owner_consent_needed", "switched back on while herder runs: {answer}");
}

#[test]
fn an_item_for_an_assignee_on_a_forbidden_account_asks_as_well() {
    let mail = mail(settings());
    let item = json!({"topic": "films", "me": "worker", "cwd": "/srv/films/src", "state": "open", "text": "cut the trailer", "check": "it is cut", "assignee": "astra-maha"});
    let refused = call(&mail.store, "goal_set", item.clone());
    assert_eq!(refused["code"], "owner_consent_needed", "{refused}");
    let path = mail.store.topic_path("films").unwrap();
    assert!(fold(&std::fs::read_to_string(path).unwrap()).tasks.is_empty(), "the item was filed all the same");
    let mut with_owner = item;
    with_owner["ownerSaid"] = json!("можно");
    let answer = call(&mail.store, "goal_set", with_owner);
    assert_ne!(answer["code"], "owner_consent_needed", "{answer}");
}

#[test]
fn an_item_for_a_role_assignee_in_a_project_is_judged() {
    let mail = mail(settings());
    let item = json!({"topic": "films", "me": "worker", "cwd": "/srv/films/src", "state": "open", "text": "cut the trailer", "check": "it is cut", "assignee": "worker@films"});
    let refused = call(&mail.store, "goal_set", item);
    assert_eq!(refused["code"], "owner_consent_needed", "{refused}");
    let path = mail.store.topic_path("films").unwrap();
    assert!(fold(&std::fs::read_to_string(path).unwrap()).tasks.is_empty(), "the item was filed all the same");
}

#[test]
fn the_written_setting_keeps_the_switch() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("mail"));
    let models = worker_models::file::write(&store, serde_json::from_value(settings()).unwrap()).unwrap();
    assert!(models.mail_asks_owner, "on by default");
    assert_eq!(models.projects["films"].mail_asks_owner, None);
}
