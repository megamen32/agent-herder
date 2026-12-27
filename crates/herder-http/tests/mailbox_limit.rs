//! A question to a chat without limit reaches the deputy: the real waker and
//! topic file, only the chats and their limit are stand-ins.

use herder::application::coordination::{
    channel_store::ChannelStore,
    mailbox::{self, Context},
};
use herder_http::{mailbox::Waker, mailbox_limit::relay};
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}},
    time::Duration,
};

struct Mail {
    _dir: tempfile::TempDir,
    store: ChannelStore,
}

impl Mail {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mail = Self { store: ChannelStore::new(dir.path().join("mail")), _dir: dir };
        for me in ["asker", "boss"] {
            mail.call("mailbox_join", json!({"topic":"t","me":me,"session":format!("session:{me}"),
                "role": (me == "boss").then_some("coordinator")}));
        }
        mail
    }

    fn call(&self, name: &str, args: Value) -> Value {
        mailbox::call(&self.store, name, args, &Context::now("mcp:test".into()).unwrap()).unwrap()
    }

    /// Everything the chats got; `boss` meets its limit at the `refused_at`th look.
    async fn delivered(&self, refused_at: usize) -> Vec<(String, String)> {
        let (sent, looks) = (Arc::new(Mutex::new(vec![])), Arc::new(AtomicUsize::new(0)));
        let store = self.store.clone();
        let mut waker = Waker::default().following(Arc::new(move |due| {
            let looks = looks.clone();
            let status = move |session: String| {
                let refused = session == "session:boss" && looks.fetch_add(1, Ordering::SeqCst) + 1 >= refused_at;
                let limit = json!({"status": if refused { "limited" } else { "ok" }, "resets_at_ms": 4_000_000_000_000_i64});
                async move { Some(json!({"status":"idle","limit":limit})) }
            };
            Box::pin(relay(store.clone(), due, status, Duration::from_millis(20)))
        }));
        for _ in 0..4 {
            waker.round(&self.store, true, |args: Value| {
                let text = |name: &str| args[name].as_str().unwrap().to_owned();
                let (sent, letter) = (sent.clone(), (text("session_ref"), text("message")));
                async move {
                    sent.lock().unwrap().push(letter);
                    Ok(())
                }
            }).await.unwrap();
            while waker.settle(&self.store).await.unwrap() {}
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        std::mem::take(&mut *sent.lock().unwrap())
    }
}

fn to(sent: &[(String, String)]) -> Vec<&str> {
    sent.iter().map(|(session, _)| session.as_str()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_to_a_chat_without_limit_goes_to_its_deputy_once() {
    for refused_at in [1, 2] {
        let mail = Mail::new();
        mail.call("mailbox_join", json!({"topic":"t","me":"stand-in","session":"session:stand-in","role":"deputy"}));
        mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"may I restart?","to":["coordinator"],"tag":"question"}));
        let sent = mail.delivered(refused_at).await;
        assert_eq!(to(&sent), ["session:boss", "session:stand-in"], "{sent:?}");
        assert!(sent[1].1.contains("may I restart?") && sent[1].1.contains("used up its limit"), "{sent:?}");
        // The deputy's answer reaches the one who asked.
        mail.call("mailbox_post", json!({"topic":"t","me":"stand-in","text":"yes","to":["asker"],"replyTo":1}));
        assert_eq!(to(&mail.delivered(1).await), ["session:asker"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_deputy_the_writer_does_not_wait_in_vain() {
    let mail = Mail::new();
    mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"may I restart?","to":["boss"],"tag":"question"}));
    let sent = mail.delivered(1).await;
    assert_eq!(to(&sent), ["session:boss", "session:asker"], "{sent:?}");
    assert!(sent[1].1.contains("nobody deputises"), "{sent:?}");
}
