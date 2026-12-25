//! A cheap program tries a question before a cold chat is woken: the real
//! waker, topic file and process, only the chat is a stand-in.

use herder::application::coordination::{
    channel_store::ChannelStore,
    first_answer::parse,
    mailbox::{self, Context},
};
use herder_http::{mailbox::Waker, mailbox_first::try_all};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

struct Mail {
    dir: tempfile::TempDir,
    store: ChannelStore,
    sent: Arc<Mutex<Vec<(String, String)>>>,
}

impl Mail {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path().join("mail"));
        let mail = Self { dir, store, sent: Arc::default() };
        for me in ["asker", "cold"] {
            mail.call("mailbox_join", json!({"topic":"t","me":me,"session":format!("session:{me}")}));
        }
        mail
    }

    fn call(&self, name: &str, args: Value) -> Value {
        mailbox::call(&self.store, name, args, &Context::now("mcp:test".into()).unwrap()).unwrap()
    }

    /// One round with a program that is this shell script.
    async fn round(&self, script: &str, timeout: u64) -> Vec<(String, String)> {
        let first = json!({"first_answer": {"name": "cheap", "command": ["/bin/sh", "-c", script],
            "folders": {"*": self.dir.path()}, "timeout_seconds": timeout}});
        let first = Arc::new(parse(&first).unwrap().unwrap());
        let store = self.store.clone();
        let mut waker = Waker::holding(Arc::new(|session, _| Box::pin(async move { session == "session:cold" }))).trying(
            Arc::new(move |due| {
                let (store, first) = (store.clone(), first.clone());
                Box::pin(async move { try_all(&store, &due, &first).await })
            }),
        );
        for _ in 0..2 {
            let deliver = |args: Value| {
                let text = |name: &str| args[name].as_str().unwrap().to_owned();
                let (sent, letter) = (self.sent.clone(), (text("session_ref"), text("message")));
                async move {
                    sent.lock().unwrap().push(letter);
                    Ok(())
                }
            };
            waker.round(&self.store, true, deliver).await.unwrap();
            while waker.settle(&self.store).await.unwrap() {}
        }
        std::mem::take(&mut *self.sent.lock().unwrap())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sure_answer_comes_from_the_program_and_the_chat_sleeps_on() {
    let mail = Mail::new();
    mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"which port?","to":["cold"],"tag":"question"}));
    let sent = mail.round("grep -q 'which port' && echo 'ANSWER: 18787'", 10).await;
    let to: Vec<&str> = sent.iter().map(|(session, _)| session.as_str()).collect();
    assert_eq!(to, ["session:asker"], "{sent:?}");
    assert!(sent[0].1.contains("18787") && sent[0].1.contains("from cheap"), "{sent:?}");
    // Not enough: asking again reaches the addressee, with the whole story.
    mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"and on 88?","to":["cold"],"tag":"question","replyTo":2}));
    let sent = mail.round("echo 'ANSWER: never asked'", 10).await;
    let cold = sent.iter().find(|(session, _)| session == "session:cold").expect("woken");
    assert!(cold.1.contains("which port?") && cold.1.contains("and on 88?"), "{sent:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_sure_answer_the_chat_is_woken_at_once() {
    for (script, timeout) in [("echo PASS", 10), ("exit 3", 10), ("exec sleep 30", 1)] {
        let mail = Mail::new();
        mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"q?","to":["cold"],"tag":"question"}));
        let sent = mail.round(script, timeout).await;
        assert_eq!(sent.len(), 1, "{script}: {sent:?}");
        assert_eq!(sent[0].0, "session:cold", "{script}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_burst_of_questions_wakes_nobody_late() {
    let mails: Vec<Mail> = (0..6).map(|_| Mail::new()).collect();
    let started = std::time::Instant::now();
    let rounds = mails.iter().map(|mail| {
        mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"q?","to":["cold"],"tag":"question"}));
        mail.round("exec sleep 30", 2)
    });
    let sent = futures_util::future::join_all(rounds).await;
    assert!(sent.iter().all(|sent| sent.len() == 1 && sent[0].0 == "session:cold"), "{sent:?}");
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
}
