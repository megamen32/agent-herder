//! The owner's decision of 28.12: a session gets letters while it has work in
//! hand. Once its item is closed, or nothing moved for a day, a letter first
//! goes to a free model, then to whoever leads the work now; the finished
//! session is woken only when nobody else can answer.

use herder::application::coordination::{
    channel_store::ChannelStore,
    first_answer::parse,
    mailbox::{self, Context},
};
use herder_http::{mailbox::Waker, mailbox_first::{Edges, handled}};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const HOUR_MS: i64 = 60 * 60 * 1000;

struct Mail {
    _dir: tempfile::TempDir,
    store: ChannelStore,
    now_ms: i64,
}

impl Mail {
    /// `old` finished its item an hour and a half ago; the item is in another topic than the letters.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path().join("mail"));
        let mail = Self { _dir: dir, store, now_ms: Context::now("t".into()).unwrap().now_ms };
        for (topic, me) in [("t", "asker"), ("t", "old"), ("t", "lead"), ("items", "old")] {
            mail.call(-48, "mailbox_join", json!({"topic":topic,"me":me,"session":format!("session:{me}")}));
        }
        mail.call(-3, "goal_set", json!({"topic":"items","me":"old","id":"fix","text":"fix it","state":"active"}));
        mail
    }

    /// `old` last moved its item more than a day ago, so its subscription has
    /// expired even though the member and session remain known.
    fn idle() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path().join("mail"));
        let mail = Self { _dir: dir, store, now_ms: Context::now("t".into()).unwrap().now_ms };
        for (topic, me) in [("t", "asker"), ("t", "old")] {
            mail.call(-48, "mailbox_join", json!({"topic":topic,"me":me,"session":format!("session:{me}")}));
        }
        mail.call(-25, "goal_set", json!({"topic":"items","me":"old","id":"fix","text":"fix it","state":"active"}));
        mail
    }

    fn call(&self, hours: i64, name: &str, args: Value) -> Value {
        let mut ctx = Context::now("mcp:test".into()).unwrap();
        ctx.now_ms = self.now_ms + hours * HOUR_MS;
        ctx.at = herder::application::coordination::timestamp(ctx.now_ms);
        mailbox::call(&self.store, name, args, &ctx).unwrap()
    }

    fn close(&self) {
        self.call(-2, "goal_set", json!({"topic":"items","me":"old","id":"fix","state":"done","note":"done"}));
    }

    fn lead(&self) {
        self.call(0, "mailbox_join", json!({"topic":"t","me":"lead","role":"coordinator","session":"session:lead"}));
    }

    fn letter(&self, tag: &str, text: &str, reply_to: Option<u64>) {
        self.call(0, "mailbox_post", json!({"topic":"t","me":"asker","to":["old"],"tag":tag,"text":text,"replyTo":reply_to}));
    }

    /// Whom the waker wakes, with a model that says `says`.
    async fn woken(&self, says: &str) -> Vec<(String, String)> {
        let first = json!({"first_answer": {"name":"cheap","models":[{"instance":"chat"}],"timeout_seconds":10}});
        let said = says.to_owned();
        let edges = Edges {
            ask: Arc::new(move |_, _| Box::pin(std::future::ready(Ok(said.clone())))),
            recall: Arc::new(|_, _| Box::pin(std::future::ready(None))),
        };
        let first = Arc::new(parse(&first).unwrap().unwrap());
        let store = self.store.clone();
        let never_cold = Arc::new(|_, waits: herder::application::coordination::channel::Waits| {
            Box::pin(async move { waits.news }) as futures_util::future::BoxFuture<'static, bool>
        });
        let mut waker = Waker::holding(never_cold).trying(Arc::new(move |due| {
            let (store, first, edges) = (store.clone(), first.clone(), edges.clone());
            Box::pin(async move { handled(&store, &due, Some(&first), &edges).await })
        }));
        let sent: Arc<Mutex<Vec<(String, String)>>> = Arc::default();
        for _ in 0..3 {
            let deliver = |args: Value| {
                let text = |name: &str| args[name].as_str().unwrap().to_owned();
                let (sent, letter) = (sent.clone(), (text("session_ref"), text("message")));
                async move {
                    sent.lock().unwrap().push(letter);
                    Ok(())
                }
            };
            waker.round(&self.store, true, deliver).await.unwrap();
            while waker.settle(&self.store).await.unwrap() {}
        }
        std::mem::take(&mut *sent.lock().unwrap())
    }
}

fn sessions(sent: &[(String, String)]) -> Vec<&str> {
    sent.iter().map(|(session, _)| session.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_session_with_its_item_open_is_woken_as_before() {
    let mail = Mail::new();
    mail.lead();
    mail.letter("question", "which port?", None);
    assert_eq!(sessions(&mail.woken("ANSWER: never asked").await), ["session:old"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn after_the_item_is_closed_the_model_answers_first() {
    let mail = Mail::new();
    mail.lead();
    mail.close();
    mail.letter("question", "which port?", None);
    let sent = mail.woken("ANSWER: 18787").await;
    assert_eq!(sessions(&sent), ["session:asker"], "{sent:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_sure_answer_the_lead_gets_the_letter_and_the_finished_session_sleeps() {
    for tag in ["question", "important"] {
        let mail = Mail::new();
        mail.lead();
        mail.close();
        mail.letter(tag, "the port is closed", None);
        let sent = mail.woken("PASS").await;
        assert_eq!(sessions(&sent), ["session:lead"], "{tag} {sent:?}");
        assert!(sent[0].1.contains("the port is closed") && sent[0].1.contains("old"), "{sent:?}");
        // The lead does not know it: then the finished session is asked after all.
        mail.call(0, "mailbox_post", json!({"topic":"t","me":"lead","to":["old"],"tag":"question","text":"only you know","replyTo":2}));
        assert_eq!(sessions(&mail.woken("PASS").await), ["session:old"], "{tag}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nobody_leads_so_the_finished_session_is_woken() {
    let mail = Mail::new();
    mail.close();
    mail.letter("question", "which port?", None);
    assert_eq!(sessions(&mail.woken("PASS").await), ["session:old"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_idle_session_unsubscribes_after_a_day_but_keeps_questions_reachable() {
    let mail = Mail::idle();
    mail.letter("report", "routine progress", None);
    assert!(mail.woken("PASS").await.is_empty(), "a report must not wake an expired subscription");

    mail.letter("question", "only old knows this", None);
    assert_eq!(sessions(&mail.woken("PASS").await), ["session:old"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_item_subscribes_again() {
    let mail = Mail::new();
    mail.lead();
    mail.close();
    mail.call(-1, "goal_set", json!({"topic":"items","me":"old","id":"next","text":"go on","state":"active"}));
    mail.letter("question", "which port?", None);
    assert_eq!(sessions(&mail.woken("PASS").await), ["session:old"]);
}

/// Most letters are in the common topic `agents`, which has no coordinator.
#[tokio::test(flavor = "multi_thread")]
async fn the_coordinator_of_the_last_project_leads_when_this_topic_has_none() {
    let mail = Mail::new();
    mail.call(0, "mailbox_join", json!({"topic":"items","me":"boss","role":"coordinator","session":"session:boss"}));
    mail.close();
    mail.letter("question", "which port?", None);
    let sent = mail.woken("PASS").await;
    assert_eq!(sessions(&sent), ["session:boss"], "{sent:?}");
    assert!(sent[0].1.contains("which port?"), "{sent:?}");
}

/// Woken sessions call themselves `id~code`. A line that kept the code once
/// made a second member of it, so its item belonged to nobody known.
#[tokio::test]
async fn an_item_taken_under_an_id_with_the_code_is_the_same_agents() {
    let mail = Mail::new();
    mail.close();
    let code = "0123456789abcdef";
    let raw = format!(r#"{{"type":"task","from":"old~{code}","id":"raw","text":"more","state":"active","at":"{}"}}"#, herder::application::coordination::timestamp(mail.now_ms - 2 * HOUR_MS));
    let path = mail.store.topic_path("items").unwrap();
    std::fs::write(&path, format!("{}{raw}\n", std::fs::read_to_string(&path).unwrap())).unwrap();
    mail.call(-1, "goal_set", json!({"topic":"new","me":format!("old~{code}"),"id":"b","text":"b","state":"active"}));
    let items = mail.store.read(&path).unwrap();
    assert_eq!(items.tasks["raw"].assignee.as_deref(), Some("old"));
    let new = mail.store.read(&mail.store.topic_path("new").unwrap()).unwrap();
    assert_eq!(new.tasks["b"].assignee.as_deref(), Some("old"));
    assert!(!std::fs::read_to_string(mail.store.topic_path("new").unwrap()).unwrap().contains(code), "a code is for its owner alone");
}

/// A letter that waits for a session without work would never be read.
#[tokio::test(flavor = "multi_thread")]
async fn an_important_letter_to_a_finished_session_is_never_left_there() {
    let mail = Mail::new();
    mail.close();
    mail.letter("important", "the build is red", None);
    let to: Vec<String> = mail.woken("LATER: a hint").await.into_iter().map(|(session, _)| session).collect();
    assert_eq!(to, ["session:old"], "nobody leads");
    let mail = Mail::new();
    mail.close();
    mail.lead();
    mail.letter("important", "the build is red", None);
    mail.woken("LATER: a hint").await;
    let file = std::fs::read_to_string(mail.store.topic_path("t").unwrap()).unwrap();
    assert!(file.contains(r#""via":"lead""#), "the lead has it: {file}");
}
