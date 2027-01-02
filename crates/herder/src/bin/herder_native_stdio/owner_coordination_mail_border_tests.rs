//! The mail border of a project with bans at the outer boundary: a letter of
//! its agent to a member on a forbidden or unknown account or model is not
//! written and asks for the owner's words.
use super::*;
use crate::auth::identity::{PrincipalId, VerifiedPrincipal};
use herder::application::coordination::channel::{GoalState, Task, fold};
use herder::application::coordination::worker_models;

/// `films` bans the maha account and Claude models; `free` bans nothing. `stranger` is of a harness
/// whose sessions herder cannot read.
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
        let session = (me == "stranger").then_some("zcode:sess_1");
        let join = json!({"topic": "films", "me": me, "session": session});
        mailbox::call(&store, "mailbox_join", join, &mailbox::Context::now("test".into()).unwrap()).unwrap();
    }
    Mail { _dir: dir, store }
}

/// The call of an agent through MCP, as `Mounted` makes it.
fn call(store: &ChannelStore, name: &str, args: Value) -> Value {
    call_with_jobs(store, None, name, args)
}

fn call_with_jobs(store: &ChannelStore, jobs: Option<Arc<herder::application::automation_jobs::JobRegistry>>, name: &str, args: Value) -> Value {
    let coordinator = OwnerCoordination {
        jobs,
        registry: Arc::new(DependencyRegistry::new()),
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

fn posts_in(store: &ChannelStore, topic: &str, from: &str) -> Vec<String> {
    let path = store.topic_path(topic).unwrap();
    fold(&std::fs::read_to_string(path).unwrap()).posts.into_iter().filter(|post| post.from == from).map(|post| post.text).collect()
}

fn posts(store: &ChannelStore, from: &str) -> Vec<String> {
    posts_in(store, "films", from)
}

/// A call made past the border, as herder itself writes.
fn direct(store: &ChannelStore, name: &str, args: Value) -> Value {
    mailbox::call(store, name, args, &mailbox::Context::now("test".into()).unwrap()).unwrap()
}

fn journal(store: &ChannelStore) -> Vec<Value> {
    let Ok(log) = std::fs::read_to_string(store.root().join("mail-border.jsonl")) else { return vec![] };
    log.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
}

fn item_of(store: &ChannelStore, id: &str) -> Task {
    fold(&std::fs::read_to_string(store.topic_path("films").unwrap()).unwrap()).tasks[id].clone()
}

/// A reply without explicit addresses has exactly one recipient: the
/// author of the parent letter, not every member of the topic.
#[test]
fn an_implicit_reply_screens_only_the_exact_visible_parent_author() {
    let mail = mail(settings());
    let parent = direct(&mail.store, "mailbox_post", json!({
        "topic":"films", "me":"astra-pro100", "text":"is the review ready?"
    }));
    let seq = parent["post"]["seq"].as_u64().unwrap();
    let answer = |seq| json!({
        "topic":"films", "me":"worker", "cwd":"/srv/films/src",
        "text":"review ready", "replyTo":seq
    });
    let sent = call(&mail.store, "mailbox_post", answer(seq));
    assert_eq!(sent["post"]["to"], json!(["astra-pro100"]), "{sent}");
    assert_eq!(posts(&mail.store, "worker"), ["review ready"]);
    let seen = |me| call(&mail.store, "mailbox_read", json!({"topic":"films","me":me,"all":true}));
    assert!(seen("astra-pro100")["posts"].as_array().unwrap().iter().any(|post| post["text"] == "review ready"));
    assert!(!seen("sonnet-own")["posts"].as_array().unwrap().iter().any(|post| post["text"] == "review ready"));

    let banned = direct(&mail.store, "mailbox_post", json!({
        "topic":"films", "me":"sonnet-own", "text":"please review"
    }));
    let held = call(&mail.store, "mailbox_post", answer(banned["post"]["seq"].as_u64().unwrap()));
    assert_eq!(held["code"], "owner_consent_needed", "{held}");
    assert_eq!(held["refused"].as_array().unwrap().len(), 1, "{held}");
    assert_eq!(held["refused"][0]["to"], "sonnet-own", "{held}");
    let missing = call(&mail.store, "mailbox_post", answer(u64::MAX));
    assert_eq!(missing["code"], "reply_to_unknown", "{missing}");
    assert_eq!(posts(&mail.store, "worker"), ["review ready"]);
}

/// One-time workflow question addresses are not ordinary joined members.
/// Exact canonical job evidence determines the recipient; forged or stale
/// addresses remain unknown, never inferred from the letter's text.
#[test]
fn a_one_time_question_requires_the_exact_recorded_worker() {
    use herder::application::automation_jobs::{JobRegistry, JobState};
    for banned in [true, false] {
        let mut config = settings();
        config["accountPlaces"]["claude/own"] = json!(["sonnet-own", "fixture-claude"]);
        if !banned {
            config["projects"]["films"].as_object_mut().unwrap().remove("without");
        }
        let mail = mail(config);
        let jobs = Arc::new(JobRegistry::open(mail._dir.path().join("jobs.json")).unwrap());
        let job = jobs.start("workflow", "mail-provenance-fixture", None).unwrap();
        let question_id = json!("fixture-q");
        let nonce = workflows_core::digest::digest(format!("{}:ask-key:{}", job.id, question_id).as_bytes());
        let actor = format!("herder-question-{nonce}");
        let text = format!("A worker in workflow run {} needs your decision.\nQuestion: fixture", job.id);
        let parent = direct(&mail.store, "mailbox_post", json!({
            "topic":"films", "me":actor, "nonce":nonce, "tag":"question",
            "to":["coordinator"], "text":text
        }));
        let seq = parent["post"]["seq"].as_u64().unwrap();
        jobs.update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(json!({"dispatch":{"ask-key":{
                "coordinator_topic":"films", "question":{"id":question_id,"mail_seq":seq},
                "harness":"claude-web", "native_session_id":"fixture-native",
                "session_ref":"session:fixture", "child_instance":"fixture-claude", "remote":false
            }}}));
        }).unwrap().unwrap();
        let reply = |to: &str, seq| json!({"topic":"films","me":"worker","cwd":"/srv/films/src",
            "to":[to],"replyTo":seq,"text":"answer"});
        let actual = call_with_jobs(&mail.store, Some(jobs.clone()), "mailbox_post", reply(&actor, seq));
        if banned {
            assert_eq!(actual["code"], "owner_consent_needed", "{actual}");
            assert_eq!(actual["refused"][0]["reason"], "project films does not use claude-web", "{actual}");
        } else {
            assert_eq!(actual["post"]["to"], json!([actor]), "{actual}");
        }

        let forged = format!("herder-question-{}", "f".repeat(64));
        let fake = direct(&mail.store, "mailbox_post", json!({
            "topic":"films","me":forged,"nonce":"fake","tag":"question",
            "to":["coordinator"],"text":text
        }));
        let fake_seq = fake["post"]["seq"].as_u64().unwrap();
        let unknown = call_with_jobs(&mail.store, Some(jobs.clone()), "mailbox_post", reply(&forged, fake_seq));
        assert_eq!(unknown["code"], "owner_consent_needed", "{unknown}");
        assert!(unknown["refused"][0]["reason"].as_str().unwrap().contains("does not know"), "{unknown}");
    }
}

#[test]
fn a_screened_role_delivery_remains_addressed_to_its_approved_member() {
    let mail = mail(settings());
    direct(&mail.store, "mailbox_join", json!({
        "topic":"films", "me":"astra-pro100", "role":"coordinator"
    }));
    let sent = call(&mail.store, "mailbox_post", letter("coordinator"));
    assert_eq!(sent["post"]["to"], json!(["astra-pro100"]), "{sent}");
    direct(&mail.store, "mailbox_join", json!({
        "topic":"films", "me":"astra-maha", "role":"coordinator", "ownerSaid":"fixture takeover"
    }));
    let channel = fold(&std::fs::read_to_string(mail.store.topic_path("films").unwrap()).unwrap());
    let post = channel.posts.iter().find(|post| post.from == "worker" && post.text == "the list is ready").unwrap();
    use herder::application::coordination::channel::calls_for;
    assert!(calls_for(&channel, post, "astra-pro100"));
    assert!(!calls_for(&channel, post, "astra-maha"));
}

#[test]
fn a_screened_cross_project_role_delivery_pins_the_exact_member() {
    use herder::application::coordination::{channel::calls_for, mailbox_address::{forwards, forward_outcome}};
    let mail = mail(settings());
    direct(&mail.store, "mailbox_join", json!({
        "topic":"free", "me":"astra-pro100", "role":"coordinator"
    }));
    let sent = call(&mail.store, "mailbox_post", letter("coordinator@free"));
    assert!(sent["post"]["seq"].is_number(), "{sent}");
    direct(&mail.store, "mailbox_join", json!({
        "topic":"free", "me":"astra-maha", "role":"coordinator", "ownerSaid":"fixture takeover"
    }));
    let source = fold(&std::fs::read_to_string(mail.store.topic_path("films").unwrap()).unwrap());
    let target = fold(&std::fs::read_to_string(mail.store.topic_path("free").unwrap()).unwrap());
    let topics = [("free".to_owned(), target.clone())];
    let copy = forwards("films", &source, &topics, 0).into_iter().find(|copy| copy.text.contains("the list is ready")).unwrap();
    let line = forward_outcome(&target, &copy, 0, "at", "copy").line.unwrap();
    let copied = fold(&line);
    let post = &copied.posts[0];
    assert_eq!(post.to, ["astra-pro100"]);
    assert!(calls_for(&target, post, "astra-pro100"));
    assert!(!calls_for(&target, post, "astra-maha"));
}

#[test]
fn an_unheld_role_cannot_be_published_to_a_guessed_future_holder() {
    let mail = mail(settings());
    direct(&mail.store, "mailbox_join", json!({"topic":"free","me":"astra-pro100"}));
    let mut args = letter("coordinator@free");
    args["ownerSaid"] = json!("fixture consent");
    let answer = call(&mail.store, "mailbox_post", args);
    assert_eq!(answer["sent"], false, "{answer}");
    assert_eq!(answer["effect"], "none", "{answer}");
    assert!(answer.get("post").is_none(), "{answer}");
    assert!(posts(&mail.store, "worker").is_empty());
}

#[test]
fn an_alias_is_not_evidence_of_the_senders_project() {
    let mail = mail(settings());
    direct(&mail.store, "mailbox_join", json!({
        "topic":"free", "me":"worker", "aliases":["alternate"]
    }));
    direct(&mail.store, "mailbox_join", json!({"topic":"free","me":"sonnet-own"}));
    let filed = direct(&mail.store, "goal_set", json!({
        "topic":"films","me":"worker","state":"open","text":"cut","check":"cut"
    }));
    assert!(filed["task"]["id"].is_string(), "{filed}");
    let answer = call(&mail.store, "mailbox_post", json!({
        "topic":"free", "me":"worker","text":"review ready","to":["sonnet-own"]
    }));
    assert_eq!(answer["code"], "owner_consent_needed", "{answer}");
    assert_eq!(answer["refused"][0]["reason"], "project films does not use Claude Sonnet", "{answer}");
    assert!(posts_in(&mail.store,"free","worker").is_empty());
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
    assert_eq!((line["member"].as_str(), line["harness"].as_str(), line["session"].as_str()), (Some("stranger"), Some("zcode"), Some("zcode:sess_1")), "{line}");
    assert_eq!(line["missing"], json!(["account", "model"]), "{line}");
}

/// The settings name `web` not; what its harness recorded does. A chat of claude.ai runs Claude, so the
/// project that bans Claude models does not take it: known and banned, held without a row to repair.
#[test]
fn a_member_the_settings_name_not_is_known_by_what_its_harness_recorded() {
    let mail = mail(settings());
    direct(&mail.store, "mailbox_join", json!({"topic": "films", "me": "web", "session": "claude-web:session_1"}));
    let refused = call(&mail.store, "mailbox_post", letter("web"));
    assert_eq!((refused["code"].as_str(), refused["refused"][0]["reason"].as_str()), (Some("owner_consent_needed"), Some("project films does not use claude-web")), "{refused}");
    assert!(posts(&mail.store, "worker").is_empty(), "the letter was written all the same");
    assert!(journal(&mail.store).is_empty(), "known and banned is nothing to repair");
    // Where nothing is banned the record is not asked for.
    let mut from_free = letter("web");
    from_free["cwd"] = json!("/srv/free/src");
    assert_ne!(call(&mail.store, "mailbox_post", from_free)["code"], "owner_consent_needed", "a project without bans holds nothing");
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

/// The common topic must not show a partially delivered letter to a held
/// reader, even when they request full history rather than their own mail.
#[test]
fn the_common_topic_does_not_show_a_partial_letter_to_the_held_reader() {
    let mail = mail(settings());
    for me in ["astra-pro100", "astra-maha"] {
        direct(&mail.store, "mailbox_join", json!({"topic": "agents", "me": me}));
    }
    let mut both = letter("astra-pro100");
    both["topic"] = json!("agents");
    both["to"] = json!(["astra-pro100", "astra-maha"]);
    let answer = call(&mail.store, "mailbox_post", both);
    assert_eq!(answer["post"]["to"], json!(["astra-pro100"]), "{answer}");

    for (me, expected) in [(Some("astra-pro100"), true), (Some("worker"), true), (Some("astra-maha"), false), (None, false)] {
        let view = call(&mail.store, "mailbox_read", json!({
            "topic": "agents", "me": me, "cursor": 0, "all": true
        }));
        let posts = view["posts"].as_array().expect("a mailbox view");
        assert_eq!(posts.iter().any(|post| post["text"] == "the list is ready"), expected, "{me:?}: {view}");
    }
}

/// A recipient without a current member record needs consent, too.
#[test]
fn a_recipient_who_has_not_joined_is_unknown() {
    let mail = mail(settings());
    let mut both = letter("astra-pro100");
    both["to"] = json!(["later-worker", "astra-maha", "astra-pro100"]);
    let answer = call(&mail.store, "mailbox_post", both);
    assert_eq!(answer["refused"][0]["to"], "later-worker", "{answer}");
    assert_eq!(answer["refused"][1]["to"], "astra-maha", "{answer}");
    assert_eq!(answer["post"]["to"], json!(["astra-pro100"]), "{answer}");
    let rows = journal(&mail.store);
    assert_eq!(rows[0]["member"], "later-worker");
    assert_eq!(rows[0]["missing"], json!(["account", "model"]));
}

/// A banned project asks even if it only bans accounts and the model is missing.
#[test]
fn an_account_only_ban_still_requires_a_known_model() {
    let mut models = settings();
    models["projects"]["films"].as_object_mut().unwrap().remove("without");
    models["accountPlaces"]["gpt/pro100"].as_array_mut().unwrap().push(json!("stranger"));
    let mail = mail(models);
    let answer = call(&mail.store, "mailbox_post", letter("stranger"));
    assert_eq!(answer["code"], "owner_consent_needed", "{answer}");
    assert_eq!(answer["refused"][0]["reason"], "herder does not know the model of stranger");
    assert!(posts(&mail.store, "worker").is_empty());
    assert_eq!(journal(&mail.store)[0]["missing"], json!(["model"]));
}

/// A letter that names nobody lies open to everyone else in the topic: it is held while one of them may
/// not read it, and named once, as the whole topic. Named beside others, the author of the letter it
/// answers gets nothing of it and is not judged alone.
#[test]
fn a_letter_that_names_nobody_is_judged_by_everyone_who_can_read_it() {
    let mail = mail(settings());
    direct(&mail.store, "mailbox_post", json!({"topic": "films", "me": "stranger", "text": "is the list ready?"}));
    let written = fold(&std::fs::read_to_string(mail.store.topic_path("films").unwrap()).unwrap()).posts;
    let mut reply = json!({"topic": "films", "me": "worker", "cwd": "/srv/films/src", "text": "yes"});
    let answer = call(&mail.store, "mailbox_post", reply.clone());
    assert_eq!((answer["code"].as_str(), answer["refused"][0]["to"].as_str()), (Some("owner_consent_needed"), Some("*films")), "{answer}");
    let reason = answer["refused"][0]["reason"].as_str().unwrap();
    assert!(reason.starts_with("a letter that names nobody can be read by all 4 members of films: 2 on an account or model your projects do not take, 1 of an account or model herder does not know"), "{reason}");
    assert!(posts(&mail.store, "worker").is_empty());
    let rows = journal(&mail.store);
    assert_eq!(rows.len(), 1, "one row for the whole topic: {rows:?}");
    assert_eq!(rows[0]["member"], "stranger", "{rows:?}");
    assert_eq!(rows[0]["session"], "zcode:sess_1", "{rows:?}");
    assert_eq!(rows[0]["missing"], json!(["account", "model"]), "{rows:?}");
    reply["to"] = json!(["astra-pro100"]);
    reply["replyTo"] = json!(written[0].seq);
    assert_ne!(call(&mail.store, "mailbox_post", reply.clone())["code"], "owner_consent_needed");
    reply.as_object_mut().unwrap().remove("to");
    reply.as_object_mut().unwrap().remove("replyTo");
    reply["ownerSaid"] = json!("можно");
    let sent = call(&mail.store, "mailbox_post", reply);
    assert_ne!(sent["code"], "owner_consent_needed", "{sent}");
    let written = posts(&mail.store, "worker");
    assert_eq!(written.len(), 2, "{written:?}");
    assert!(written[1].starts_with("The owner said: «можно»\nyes"), "{written:?}");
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

/// Herder's letter to the assignee is the caller's writing too: with a held reader nothing of the item changes.
#[test]
fn an_item_for_an_assignee_on_a_forbidden_account_asks_as_well() {
    let mail = mail(settings());
    let item = json!({"topic": "films", "me": "worker", "cwd": "/srv/films/src", "state": "open", "text": "cut the trailer", "check": "it is cut", "assignee": "astra-maha"});
    let refused = call(&mail.store, "goal_set", item.clone());
    assert_eq!((refused["code"].as_str(), refused["refused"][0]["to"].as_str(), refused["effect"].as_str()), (Some("owner_consent_needed"), Some("astra-maha"), Some("none")), "{refused}");
    let message = refused["message"].as_str().unwrap();
    assert!(message.starts_with("owner_consent_needed: nothing is changed, since herder would write to astra-maha: project films does not take gpt maha."), "{message}");
    assert!(fold(&std::fs::read_to_string(mail.store.topic_path("films").unwrap()).unwrap()).tasks.is_empty(), "the item was filed all the same");
    assert!(journal(&mail.store).is_empty(), "known and banned is nothing to repair");
    let mut with_owner = item;
    with_owner["ownerSaid"] = json!("можно");
    let answer = call(&mail.store, "goal_set", with_owner);
    assert_ne!(answer["code"], "owner_consent_needed", "{answer}");
    assert_eq!(answer["asked"], "astra-maha", "{answer}");
    let task = item_of(&mail.store, answer["task"]["id"].as_str().unwrap());
    assert_eq!(task.goal.text, "The owner said: «можно»\ncut the trailer", "the owner's words stay with the item");
}

/// A role of the project names whoever holds it.
#[test]
fn an_item_for_a_role_assignee_in_a_project_is_judged() {
    let mail = mail(settings());
    direct(&mail.store, "mailbox_join", json!({"topic": "films", "me": "astra-maha", "role": "cutter", "about": "cuts"}));
    let item = json!({"topic": "films", "me": "worker", "cwd": "/srv/films/src", "state": "open", "text": "cut the trailer", "check": "it is cut", "assignee": "cutter@films"});
    let refused = call(&mail.store, "goal_set", item);
    assert_eq!((refused["code"].as_str(), refused["refused"][0]["to"].as_str()), (Some("owner_consent_needed"), Some("astra-maha")), "{refused}");
    assert!(refused["message"].as_str().unwrap().starts_with("owner_consent_needed: nothing is changed, since herder would write to astra-maha"), "{refused}");
    assert!(fold(&std::fs::read_to_string(mail.store.topic_path("films").unwrap()).unwrap()).tasks.is_empty(), "the item was filed all the same");
}

/// Herder's news to those who follow an item is held with the change that makes it.
#[test]
fn news_to_the_followers_of_an_item_is_held_with_the_change() {
    let mail = mail(settings());
    let filed = direct(&mail.store, "goal_set", json!({"topic": "films", "me": "astra-pro100", "state": "open", "text": "cut the trailer", "check": "it is cut"}));
    let id = filed["task"]["id"].as_str().unwrap().to_owned();
    direct(&mail.store, "goal_set", json!({"topic": "films", "me": "stranger", "id": id, "follow": true}));
    let taken = call(&mail.store, "goal_set", json!({"topic": "films", "me": "worker", "cwd": "/srv/films/src", "id": id, "state": "active", "assignee": "worker"}));
    assert_ne!(taken["code"], "owner_consent_needed", "{taken}");
    let closed = json!({"topic": "films", "me": "worker", "cwd": "/srv/films/src", "id": id, "state": "done", "note": "the trailer is cut"});
    let held = call(&mail.store, "goal_set", closed.clone());
    assert_eq!((held["code"].as_str(), held["refused"][0]["to"].as_str()), (Some("owner_consent_needed"), Some("stranger")), "{held}");
    assert_eq!(item_of(&mail.store, &id).goal.state, GoalState::Active, "the item was closed all the same");
    assert_eq!(journal(&mail.store)[0]["tool"], "goal_set");
    let mut with_owner = closed;
    with_owner["ownerSaid"] = json!("можно");
    let answer = call(&mail.store, "goal_set", with_owner);
    assert_ne!(answer["code"], "owner_consent_needed", "{answer}");
    assert_eq!(answer["told"], json!(["stranger"]), "{answer}");
    let task = item_of(&mail.store, &id);
    assert_eq!(task.goal.state, GoalState::Done);
    assert_eq!(task.goal.text, "cut the trailer", "the item keeps its words");
    assert!(task.goal.note.as_deref().unwrap().starts_with("The owner said: «можно»\nthe trailer is cut"), "{:?}", task.goal.note);
    let posts = fold(&std::fs::read_to_string(mail.store.topic_path("films").unwrap()).unwrap()).posts;
    let news: Vec<&str> = posts.iter().filter(|post| post.to.iter().any(|to| to == "stranger")).map(|post| post.text.as_str()).collect();
    assert!(news.iter().any(|text| text.contains("\nworker says: The owner said: «можно»\nthe trailer is cut")), "{news:?}");
}

/// Herder's own hand-out jobs are outside the border on both sides: what they file goes out, and they get letters.
#[test]
fn herders_hand_out_jobs_are_outside_the_border() {
    let mail = mail(settings());
    direct(&mail.store, "mailbox_join", json!({"topic": "films", "me": "herder-hands-job-1"}));
    let item = json!({"topic": "films", "me": "herder-hands-job-1", "cwd": "/srv/films/src", "state": "open", "text": "cut the trailer", "check": "it is cut", "assignee": "stranger"});
    let answer = call(&mail.store, "goal_set", item);
    assert_ne!(answer["code"], "owner_consent_needed", "{answer}");
    assert_eq!(answer["asked"], "stranger", "{answer}");
    let sent = call(&mail.store, "mailbox_post", letter("herder-hands-job-1"));
    assert_ne!(sent["code"], "owner_consent_needed", "{sent}");
    assert_eq!(posts(&mail.store, "worker"), ["the list is ready"]);
}

/// Working in a project shows in its topic as well as in its folder: an open item there holds what the
/// member writes elsewhere, and a dropped one holds no more.
#[test]
fn an_open_item_in_a_banned_project_holds_the_members_letters_from_any_folder() {
    let mail = mail(settings());
    direct(&mail.store, "mailbox_join", json!({"topic": "free", "me": "stranger", "session": "zcode:sess_1"}));
    let filed = direct(&mail.store, "goal_set", json!({"topic": "films", "me": "worker", "state": "open", "text": "cut the trailer", "check": "it is cut"}));
    let mut letter = json!({"topic": "free", "me": "worker", "text": "the list is ready", "to": ["stranger"]});
    let held = call(&mail.store, "mailbox_post", letter.clone());
    assert_eq!((held["code"].as_str(), held["refused"][0]["to"].as_str()), (Some("owner_consent_needed"), Some("stranger")), "{held}");
    assert!(posts_in(&mail.store, "free", "worker").is_empty());
    direct(&mail.store, "goal_set", json!({"topic": "films", "me": "worker", "id": filed["task"]["id"], "state": "cancelled"}));
    assert_ne!(call(&mail.store, "mailbox_post", letter)["code"], "owner_consent_needed");
    assert_eq!(posts_in(&mail.store, "free", "worker"), ["the list is ready"]);
}

#[test]
fn mail_uses_the_project_the_sender_is_working_in_not_all_their_projects() {
    let mail = mail(settings());
    direct(&mail.store, "mailbox_join", json!({
        "topic": "free", "me": "coordinator", "role": "coordinator", "about": "coordinates the project"
    }));
    direct(&mail.store, "mailbox_join", json!({"topic": "films", "me": "coordinator"}));
    let filed = direct(&mail.store, "goal_set", json!({
        "topic": "films", "me": "coordinator", "state": "open", "text": "cut the trailer", "check": "it is cut",
        "assignee": "astra-pro100"
    }));
    assert!(filed["task"]["id"].is_string(), "{filed}");
    assert_eq!(filed["task"]["assignee"], "astra-pro100", "{filed}");
    for topic in ["free", "general"] {
        direct(&mail.store, "mailbox_join", json!({"topic": topic, "me": "sonnet-own"}));
    }

    let letter = |topic| json!({"topic": topic, "me": "coordinator", "text": "review ready", "to": ["sonnet-own"]});
    let sent = call(&mail.store, "mailbox_post", letter("free"));
    assert_eq!(sent["post"]["to"], json!(["sonnet-own"]), "{sent}");
    assert_eq!(posts_in(&mail.store, "free", "coordinator"), ["review ready"]);

    let held = call(&mail.store, "mailbox_post", letter("films"));
    assert_eq!(held["code"], "owner_consent_needed", "{held}");
    assert_eq!(held["refused"][0]["reason"], "project films does not use Claude Sonnet", "{held}");
    assert!(!posts(&mail.store, "coordinator").iter().any(|text| text == "review ready"));

    // A letter can be addressed to another project without changing where the sender works.
    let mut cross_project = letter("free");
    cross_project["cwd"] = json!("/srv/films/src");
    let held = call(&mail.store, "mailbox_post", cross_project);
    assert_eq!(held["refused"][0]["reason"], "project films does not use Claude Sonnet", "{held}");
    assert_eq!(posts_in(&mail.store, "free", "coordinator"), ["review ready"]);

    let ambiguous = call(&mail.store, "mailbox_post", letter("general"));
    let reason = "herder cannot determine the sender's project";
    assert_eq!(ambiguous["code"], "owner_consent_needed", "{ambiguous}");
    assert_eq!(ambiguous["refused"][0]["reason"], reason, "{ambiguous}");
    assert!(!ambiguous["message"].as_str().unwrap().contains("films"), "{ambiguous}");
    assert!(posts_in(&mail.store, "general", "coordinator").is_empty());
    let rows = journal(&mail.store);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["reason"], reason, "{rows:?}");
    assert!(rows[0].get("projects").is_none(), "{rows:?}");

    let mut unscoped = letter("general");
    unscoped["me"] = json!("visitor");
    let sent = call(&mail.store, "mailbox_post", unscoped);
    assert_eq!(sent["post"]["to"], json!(["sonnet-own"]), "{sent}");
    assert_eq!(sent["warning"], reason, "{sent}");
    assert_eq!(journal(&mail.store)[1]["reason"], reason);
}

#[test]
fn the_written_setting_keeps_the_switch() {
    let dir = tempfile::tempdir().unwrap();
    let store = ChannelStore::new(dir.path().join("mail"));
    let models = worker_models::file::write(&store, serde_json::from_value(settings()).unwrap()).unwrap();
    assert!(models.mail_asks_owner, "on by default");
    assert_eq!(models.projects["films"].mail_asks_owner, None);
}

#[path = "owner_coordination_mail_border_question_model_tests.rs"]
mod question_model;
