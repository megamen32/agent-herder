//! A free model tries a question before a cold chat is woken: the real
//! waker and topic file; the chats are stand-ins.

use herder::application::coordination::{
    channel_store::ChannelStore,
    first_answer::parse,
    mailbox::{self, Context},
};
use herder_http::{mailbox::Waker, mailbox_first::{Edges, handled}};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

struct Mail {
    dir: tempfile::TempDir,
    store: ChannelStore,
    sent: Arc<Mutex<Vec<(String, String)>>>,
    prompts: Arc<Mutex<Vec<String>>>,
    recalled: Arc<Mutex<Option<String>>>,
}

type Said = Option<Result<&'static str, &'static str>>;

impl Mail {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path().join("mail"));
        let mail = Self { dir, store, sent: Arc::default(), prompts: Arc::default(), recalled: Arc::default() };
        for me in ["asker", "cold"] {
            mail.call("mailbox_join", json!({"topic":"t","me":me,"session":format!("session:{me}")}));
        }
        mail
    }

    fn call(&self, name: &str, args: Value) -> Value {
        mailbox::call(&self.store, name, args, &Context::now("mcp:test".into()).unwrap()).unwrap()
    }

    /// One round with models that say this, in the order they are asked; an
    /// error is a model that does not answer, `None` one that never comes back.
    async fn round(&self, models: &[Said]) -> Vec<(String, String)> {
        let list = (0..models.len()).map(|model| json!({"instance": model.to_string()})).collect();
        self.round_of(list, models).await
    }

    /// The same with the models as the setting names them.
    async fn round_of(&self, list: Vec<Value>, models: &[Said]) -> Vec<(String, String)> {
        let first = json!({"first_answer": {"name": "cheap", "models": list, "folders": {"*": self.dir.path()}, "timeout_seconds": 1}});
        let first = Arc::new(parse(&first).unwrap().unwrap());
        let (says, prompts) = (models.to_vec(), self.prompts.clone());
        let recalled = self.recalled.clone();
        let edges = Edges {
            ask: Arc::new(move |model, prompt| {
                prompts.lock().unwrap().push(prompt);
                let said = says[model.name().parse::<usize>().unwrap()];
                Box::pin(async move {
                    match said {
                        Some(said) => said.map(str::to_owned).map_err(str::to_owned),
                        None => std::future::pending().await,
                    }
                })
            }),
            recall: Arc::new(move |session, word| {
                let snippet = recalled.lock().unwrap().clone().unwrap_or_else(|| format!("{session} said {word}"));
                let found = json!({"matches": [{"message_no": 7, "role": "assistant", "snippet": snippet}]});
                Box::pin(std::future::ready(Some(found)))
            }),
        };
        let store = self.store.clone();
        let mut waker = Waker::holding(Arc::new(|session, _| Box::pin(async move { session == "session:cold" }))).trying(
            Arc::new(move |due| {
                let (store, first, edges) = (store.clone(), first.clone(), edges.clone());
                Box::pin(async move { handled(&store, &due, Some(&first), &edges).await })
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
async fn a_sure_answer_comes_from_the_model_and_the_chat_sleeps_on() {
    let mail = Mail::new();
    mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"which port?","to":["cold"],"tag":"question"}));
    let sent = mail.round(&[Some(Ok("ANSWER: 18787"))]).await;
    let to: Vec<&str> = sent.iter().map(|(session, _)| session.as_str()).collect();
    assert_eq!(to, ["session:asker"], "{sent:?}");
    assert!(sent[0].1.contains("18787") && sent[0].1.contains("from cheap"), "{sent:?}");
    // Not enough: asking again reaches the addressee, with the whole story.
    mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"and on 88?","to":["cold"],"tag":"question","replyTo":2}));
    let sent = mail.round(&[Some(Ok("ANSWER: never asked"))]).await;
    let cold = sent.iter().find(|(session, _)| session == "session:cold").expect("woken");
    assert!(cold.1.contains("which port?") && cold.1.contains("and on 88?"), "{sent:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn screened_mail_in_another_topic_never_reaches_the_fast_model_through_session_recall() {
    let mail = Mail::new();
    const SECRET: &str = "CROSS_TOPIC_SCREENED_MARKER";
    // The same underlying chat has another member name in the other topic.
    mail.call("mailbox_join", json!({"topic":"private","me":"other-cold","session":"session:cold"}));
    mail.call("mailbox_join", json!({"topic":"private","me":"writer"}));
    let ctx = Context::now("mcp:test".into()).unwrap();
    mailbox::call_with_audience(&mail.store, "mailbox_post", json!({
        "topic":"private","me":"writer","text":SECRET,"to":["other-cold"],"tag":"important"
    }), &ctx, None, Some(&["other-cold".to_owned()])).unwrap();
    let delivered = mail.round(&[Some(Ok("NOW: never asked"))]).await;
    assert!(delivered.iter().any(|(session, text)| session == "session:cold" && text.contains(SECRET)), "{delivered:?}");
    assert!(mail.prompts.lock().unwrap().is_empty());
    // Transcript search knows a session, not a mailbox audience or source topic.
    *mail.recalled.lock().unwrap() = Some(format!("session:cold recalled {SECRET}"));
    mail.call("mailbox_post", json!({
        "topic":"t","me":"asker","text":"what is WAKE_TICK?","to":["cold"],"tag":"question"
    }));
    mail.round(&[Some(Ok("PASS"))]).await;
    let prompts = mail.prompts.lock().unwrap();
    assert_eq!(prompts.len(), 1, "ordinary question still reaches the fast-answer model");
    assert!(prompts[0].contains("what is WAKE_TICK?"));
    assert!(!prompts[0].contains(SECRET), "screened cross-topic mail leaked through raw transcript recall");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_sure_answer_the_chat_is_woken_at_once() {
    for said in [Some(Ok("PASS")), Some(Err("runner_busy")), None] {
        let mail = Mail::new();
        mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"q?","to":["cold"],"tag":"question"}));
        let sent = mail.round(&[said]).await;
        assert_eq!(sent.len(), 1, "{said:?}: {sent:?}");
        assert_eq!(sent[0].0, "session:cold", "{said:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_burst_of_questions_wakes_nobody_late() {
    let mails: Vec<Mail> = (0..6).map(|_| Mail::new()).collect();
    let started = std::time::Instant::now();
    let rounds = mails.iter().map(|mail| {
        mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"q?","to":["cold"],"tag":"question"}));
        mail.round(&[None])
    });
    let sent = futures_util::future::join_all(rounds).await;
    assert!(sent.iter().all(|sent| sent.len() == 1 && sent[0].0 == "session:cold"), "{sent:?}");
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_model_is_asked_only_when_the_one_before_is_silent() {
    for (first, by_model) in [(Some(Err("runner_busy")), true), (None, true), (Some(Ok("PASS")), false)] {
        let mail = Mail::new();
        mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"q?","to":["cold"],"tag":"question"}));
        let sent = mail.round(&[first, Some(Ok("ANSWER: from the second"))]).await;
        let to = if by_model { "session:asker" } else { "session:cold" };
        assert_eq!((sent.len(), sent[0].0.as_str()), (1, to), "{first:?} {sent:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_model_sees_the_chat_the_items_and_the_code() {
    let mail = Mail::new();
    let git = |args: &[&str]| {
        let mut git = std::process::Command::new("git");
        git.arg("-C").arg(mail.dir.path()).args(["-c", "user.name=t", "-c", "user.email=t@t"]).args(args);
        assert!(git.output().unwrap().status.success(), "{args:?}");
    };
    std::fs::write(mail.dir.path().join("a.rs"), "const WAKE_TICK: u8 = 15;\n").unwrap();
    git(&["init", "-q"]);
    git(&["add", "a.rs"]);
    git(&["commit", "-qm", "x"]);
    mail.call("goal_set", json!({"topic":"u","me":"cold","id":"tick-1","text":"tune the waker","state":"active"}));
    mail.call("mailbox_post", json!({"topic":"t","me":"asker","text":"what is WAKE_TICK?","to":["cold"],"tag":"question"}));
    mail.round(&[Some(Ok("ANSWER: 15"))]).await;
    let prompts = mail.prompts.lock().unwrap();
    for part in ["session:cold said WAKE_TICK", "u/tick-1 [in work]: tune the waker", "a.rs:1:const WAKE_TICK: u8 = 15;"] {
        assert!(prompts[0].contains(part), "{part}: {}", prompts[0]);
    }
}

fn important(text: &str) -> Value {
    json!({"topic":"t","me":"asker","text":text,"to":["cold"],"tag":"important"})
}

/// The owner, 28.12: let a free model say whether an important letter is that.
#[tokio::test(flavor = "multi_thread")]
async fn an_important_letter_that_can_wait_comes_with_the_next_one() {
    let mail = Mail::new();
    mail.call("mailbox_post", important("the series is merged"));
    assert_eq!(mail.round(&[Some(Ok("LATER: a result, nothing to do"))]).await, [], "the chat sleeps on");
    let prompt = mail.prompts.lock().unwrap()[0].clone();
    assert!(prompt.contains("the series is merged") && !prompt.contains("ANSWER"), "{prompt}");
    assert_eq!(mail.round(&[Some(Ok("NOW: x"))]).await, [], "it is judged once");
    assert_eq!(mail.prompts.lock().unwrap().len(), 1);
    mail.call("mailbox_post", important("main is broken"));
    let sent = mail.round(&[Some(Ok("NOW: broken"))]).await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].1.contains("the series is merged") && sent[0].1.contains("main is broken"), "{sent:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_important_letter_wakes_when_the_model_says_so_or_nothing_clear() {
    for said in [Some(Ok("NOW: broken")), Some(Ok("I think LATER")), Some(Err("runner_busy")), None] {
        let mail = Mail::new();
        mail.call("mailbox_post", important("main is broken"));
        let sent = mail.round(&[said]).await;
        assert_eq!(sent.len(), 1, "{said:?}: {sent:?}");
        assert_eq!(sent[0].0, "session:cold", "{said:?}");
    }
}

/// 29.12: with both ChatGPT accounts busy the small reserve kept back new work
/// and "it is open again".
#[tokio::test(flavor = "multi_thread")]
async fn the_small_reserve_model_keeps_no_letter_back() {
    let mail = Mail::new();
    mail.call("mailbox_post", important("the item is open again"));
    let list = vec![json!({"instance":"0"}), json!({"url":"http://reserve","model":"1"})];
    let sent = mail.round_of(list, &[Some(Err("node_busy")), Some(Ok("LATER: a status"))]).await;
    assert_eq!((sent.len(), mail.prompts.lock().unwrap().len()), (1, 1), "{sent:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_writer_who_insists_goes_past_the_model() {
    let mail = Mail::new();
    let first = mail.call("mailbox_post", important("please look at it"));
    assert!(first["mayWait"].as_str().is_some_and(|hint| hint.contains("replyTo")), "{first}");
    mail.round(&[Some(Ok("LATER: a hint"))]).await;
    let mut again = important("no, main is broken");
    again["replyTo"] = json!(1);
    mail.call("mailbox_post", again);
    let sent = mail.round(&[Some(Ok("LATER: never asked"))]).await;
    assert_eq!((sent.len(), mail.prompts.lock().unwrap().len()), (1, 1), "{sent:?}");
}
