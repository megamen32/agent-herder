//! The owner's decision of 27.12: a report wakes nobody. It comes with the next
//! letter that does wake, unless its reader waits for it.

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

/// k3s #153, 27.12: "the next one starts after the report of the one before".
#[tokio::test(flavor = "multi_thread")]
async fn a_report_that_answers_what_its_reader_wrote_wakes_the_reader() {
    for tag in ["question", "important", "plan"] {
        let mut mail = Mail::new();
        let asked = mail.letter("warm", "a", tag, "I start after your report", None);
        mail.letter("a", "warm", "report", "done, go on", Some(asked));
        assert_eq!(mail.delivered().await.len(), 1, "{tag}");
    }
    let mut mail = Mail::new();
    let told = mail.letter("warm", "a", "report", "rolled out", None);
    mail.letter("a", "warm", "report", "thanks", Some(told));
    assert_eq!(mail.delivered().await, [], "a report about a report");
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
