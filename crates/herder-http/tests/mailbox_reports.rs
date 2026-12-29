//! The owner's decision of 28.12: only a breakage (`important`) and a question
//! wake, and the answer to a question. Every other letter comes with the next
//! one that does.

use herder::application::{
    coordination::{
        channel_store::ChannelStore,
        mailbox::{self, Context},
        mailbox_cold::Cooling,
    },
    lease_queue::{self, LiveScan, Operation},
    lease_turn,
};
use herder_http::mailbox::Waker;
use serde_json::{Value, json};
use std::{sync::{Arc, Mutex}, time::Duration};

type Sent = Arc<Mutex<Vec<(String, String)>>>;

/// Two chats that take mail: one ended its turn a minute ago, one is in a turn.
struct Mail {
    dir: tempfile::TempDir,
    store: ChannelStore,
    context: Context,
    waker: Waker,
    sent: Sent,
}

impl Mail {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        let context = Context::now("mcp:test".into()).unwrap();
        let now_ms = context.now_ms;
        let waker = Waker::holding(Arc::new(move |session, waits| {
            let state = if session == "session:busy" { "running" } else { "idle" };
            let status = json!({"status": state, "lastActivityAt": now_ms - 60_000});
            Box::pin(async move { Cooling::default().holds(Some(&status), waits, now_ms) })
        }));
        let mail = Self { dir, store, context, waker, sent: Sent::default() };
        for me in ["warm", "busy"] {
            mail.call("mailbox_join", json!({"topic":"t","me":me,"session":format!("session:{me}")}));
        }
        mail
    }

    fn call(&self, name: &str, args: Value) -> Value {
        mailbox::call(&self.store, name, args, &self.context).unwrap()
    }

    /// The number of the letter.
    fn letter(&self, from: &str, to: &str, tag: &str, text: &str, reply_to: Option<u64>) -> u64 {
        let args = json!({"topic":"t","me":from,"to":[to],"tag":tag,"text":text,"replyTo":reply_to});
        self.call("mailbox_post", args)["post"]["seq"].as_u64().unwrap()
    }

    /// What one pass of the waker delivers: (session, notice).
    async fn delivered(&mut self) -> Vec<(String, String)> {
        let sent = self.sent.clone();
        let deliver = move |args: Value| {
            let sent = sent.clone();
            async move {
                let text = |name: &str| args[name].as_str().unwrap().to_owned();
                sent.lock().unwrap().push((text("session_ref"), text("message")));
                Ok(())
            }
        };
        self.waker.round(&self.store, true, deliver).await.unwrap();
        while self.waker.settle(&self.store).await.unwrap() {}
        std::mem::take(&mut *self.sent.lock().unwrap())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shadow_handover_still_wakes_the_same_chat() {
    let mut mail = Mail::new();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    mail.waker = mail.waker.observing(Arc::new(|_| Box::pin(async {
        Some(json!({"model":"opus-5-6","status":"idle","lastActivityAt":1,
            "meta":{"contextTokens":300000,"cutChars":2900},"limit":{"status":"unknown"}}))
    })), Arc::new(move |line| { let _ = tx.send(line); }));
    mail.letter("a", "warm", "important", "it broke", None);
    let sent = mail.delivered().await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "session:warm");
    let line = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
    assert!(line.contains("mailbox wake choice topic=t member=warm choice=HandOver old=2.4 new=0.376"), "{line}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_report_wakes_nobody_and_comes_with_the_next_letter_that_does() {
    let mut mail = Mail::new();
    mail.letter("a", "warm", "report", "rolled out", None);
    mail.letter("a", "warm", "log", "step 3", None);
    mail.letter("a", "busy", "report", "for the running turn", None);
    let sent = mail.delivered().await;
    let sessions: Vec<&str> = sent.iter().map(|(session, _)| session.as_str()).collect();
    assert_eq!(sessions, ["session:busy"], "a running turn takes it at no cost, a finished one is not started again");
    mail.letter("a", "warm", "important", "it broke", None);
    let sent = mail.delivered().await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    for text in ["it broke", "rolled out", "step 3"] {
        assert!(sent[0].1.contains(text), "{text}: {}", sent[0].1);
    }
}

/// bezhands #491-#510, 28.12: "I start now, do not touch it until I report" woke
/// three chats, and so did a letter without a tag.
#[tokio::test(flavor = "multi_thread")]
async fn a_plan_or_a_letter_without_a_tag_wakes_nobody() {
    let mut mail = Mail::new();
    let letter = |tag: Value| json!({"topic":"t","me":"a","to":["warm"],"tag":tag,"text":"I start now"});
    for tag in [json!("plan"), Value::Null, json!("urgent")] {
        let sent = mail.call("mailbox_post", letter(tag.clone()));
        assert!(sent["mayWait"].is_string(), "the writer hears of it: {tag} {sent}");
    }
    assert_eq!(mail.delivered().await, []);
    assert!(mail.call("mailbox_post", letter(json!("question")))["mayWait"].is_null());
    assert_eq!(mail.delivered().await.len(), 1);
}

/// Whoever asked stands still until the answer comes, whatever its tag.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_answer_to_a_question_wakes_like_a_question() {
    for (asked, answered, woken) in [
        ("question", "report", 1),
        ("question", "", 1),
        ("important", "report", 0),
        ("plan", "report", 0),
        ("report", "report", 0),
    ] {
        let mut mail = Mail::new();
        let first = mail.letter("warm", "a", asked, "how?", None);
        mail.letter("a", "warm", answered, "so", Some(first));
        assert_eq!(mail.delivered().await.len(), woken, "{asked} {answered}");
    }
}

/// The owner, 28.12: a letter should carry its whole context, so it must not
/// cost its reader one more call.
#[tokio::test(flavor = "multi_thread")]
async fn the_longest_letter_comes_in_full() {
    let mut mail = Mail::new();
    let text = "ж".repeat(8 * 1024);
    mail.letter("a", "warm", "question", &text, None);
    let sent = mail.delivered().await;
    assert!(sent[0].1.contains(&text));
}

/// k3s #154, #157 and #161, 27.12: a letter that came in a notice, then a read
/// after its number, and the letter just read woke its reader once more.
#[tokio::test(flavor = "multi_thread")]
async fn a_letter_read_by_cursor_does_not_wake_its_reader_again() {
    let mut mail = Mail::new();
    let first = mail.letter("a", "warm", "important", "first", None);
    assert_eq!(mail.delivered().await.len(), 1);
    mail.letter("a", "busy", "important", "for another one", None);
    let next = mail.letter("a", "warm", "important", "next", None);
    let read = mail.call("mailbox_read", json!({"topic":"t","me":"warm","cursor":next - 1}));
    assert_eq!(read["posts"][0]["text"], "next", "{read}");
    let sent = mail.delivered().await;
    let sessions: Vec<&str> = sent.iter().map(|(session, _)| session.as_str()).collect();
    assert_eq!(sessions, ["session:busy"], "warm was told of #{first} and has read #{next}");
    let missed = mail.letter("a", "warm", "important", "missed", None);
    let last = mail.letter("a", "warm", "important", "last", None);
    mail.call("mailbox_read", json!({"topic":"t","me":"warm","cursor":last - 1}));
    let sent = mail.delivered().await;
    assert!(sent.len() == 1 && sent[0].1.contains("missed"), "#{missed} was jumped over: {sent:?}");
}

/// Whoever waits in a queue for a resource was told to stop polling.
#[tokio::test(flavor = "multi_thread")]
async fn the_turn_in_a_queue_wakes() {
    let mut mail = Mail::new();
    mail.call("mailbox_join", json!({"topic":"resources","me":"warm","session":"session:warm"}));
    let leases = mail.dir.path().join("leases");
    for (id, holder) in [(1, "first"), (2, "warm")] {
        let place = lease_queue::acquire_op(holder, Some(600), None, None, Duration::new(100, id));
        lease_queue::apply(&leases, "phone", place, 100);
    }
    lease_turn::pass(&mail.store, &leases, &mut LiveScan::default(), 101);
    lease_queue::apply(&leases, "phone", Operation::Release("first".into()), 102);
    lease_turn::pass(&mail.store, &leases, &mut LiveScan::default(), 103);
    let sent = mail.delivered().await;
    assert!(sent.iter().any(|(_, text)| text.contains("Your turn: phone")), "{sent:?}");
}

/// The owner, 28.12: `/take` in a Dot's chat makes it theirs, letters wait; `/work`
/// gives it back and the waiting letters come as one message.
#[tokio::test(flavor = "multi_thread")]
async fn letters_wait_while_the_owner_has_the_chat_and_then_come_together() {
    let mut mail = Mail::new();
    let has = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let asked = has.clone();
    let waker = std::mem::take(&mut mail.waker);
    mail.waker = waker.leaving(Arc::new(move |session| {
        let taken = session == "session:warm" && asked.load(std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move { taken })
    }));
    mail.letter("a", "warm", "important", "first", None);
    mail.letter("a", "busy", "important", "for another chat", None);
    let sessions: Vec<String> = mail.delivered().await.into_iter().map(|(session, _)| session).collect();
    assert_eq!(sessions, ["session:busy"]);
    mail.letter("a", "warm", "question", "second", None);
    assert_eq!(mail.delivered().await, [], "a new letter does not get through either");
    has.store(false, std::sync::atomic::Ordering::SeqCst);
    mail.waker = Waker::default();
    let sent = mail.delivered().await;
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].1.contains("first") && sent[0].1.contains("second"), "{}", sent[0].1);
}
