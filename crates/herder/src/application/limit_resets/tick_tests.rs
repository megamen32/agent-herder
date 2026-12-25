//! The whole path against a provider on a local port, with a chosen clock.
use super::*;
use crate::adapters::limit_resets::{Access, logins::Source};
use plan::{HOUR, MINUTE};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const END: i64 = 1_798_387_199_000;

#[derive(Default)]
struct Fake {
    lists: u32,
    /// Request ids of the attempts to spend, in order.
    uses: Vec<String>,
    spent: bool,
    lose_answers: u32,
    busy: bool,
    weekly_used: u32,
    looks: u32,
    /// The owner used the reset by hand.
    card_gone: bool,
}

/// `None` closes the connection without an answer.
fn respond(fake: &mut Fake, head: &str, body: &str) -> Option<(u16, String)> {
    if head.starts_with("GET /api/monitor") {
        fake.looks += 1;
        let used = if fake.spent { 0 } else { fake.weekly_used };
        let row = format!(r#"{{"type":"CREDIT_LIMIT","unit":6,"percentage":{used}}}"#);
        return Some((200, format!(r#"{{"code":200,"success":true,"data":{{"limits":[{row}]}}}}"#)));
    }
    if head.starts_with("GET") {
        fake.lists += 1;
        if fake.busy {
            return Some((429, "{}".into()));
        }
        let card = r#"{"recordId":5,"grantType":"GLOBAL","expireTime":"2026-12-27 23:59:59","available":true}"#;
        let cards = if fake.spent || fake.card_gone { "" } else { card };
        let data = format!(r#"{{"customerId":7,"weekResets":[{cards}],"fiveHourResets":[]}}"#);
        return Some((200, format!(r#"{{"code":200,"success":true,"data":{data}}}"#)));
    }
    let sent: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!((&sent["recordId"], &sent["resetType"]), (&json!(5), &json!("WEEK")));
    fake.uses.push(sent["requestId"].as_str().unwrap().into());
    assert!(!fake.spent, "spent twice");
    fake.spent = true;
    if fake.lose_answers > 0 {
        fake.lose_answers -= 1;
        return None;
    }
    Some((200, r#"{"code":200,"success":true}"#.into()))
}

struct Stand {
    fake: Arc<Mutex<Fake>>,
    provider: Provider,
    dir: tempfile::TempDir,
    letters: Mutex<Vec<String>>,
    when_exhausted: Vec<String>,
}

impl Stand {
    async fn new(fake: Fake) -> Self {
        let listener = crate::test_ports::loopback_listener_async();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let fake = Arc::new(Mutex::new(fake));
        let state = fake.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut raw = Vec::new();
                let (head, body) = loop {
                    let mut chunk = [0; 4096];
                    let read = socket.read(&mut chunk).await.unwrap();
                    raw.extend_from_slice(&chunk[..read]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else { continue };
                    let length = head
                        .lines()
                        .find_map(|line| line.to_lowercase().strip_prefix("content-length: ")?.parse::<usize>().ok());
                    if body.len() >= length.unwrap_or(0) {
                        break (head.to_owned(), body.to_owned());
                    }
                };
                let Some((status, body)) = respond(&mut state.lock().unwrap(), &head, &body) else { continue };
                let answer = format!(
                    "HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(answer.as_bytes()).await;
            }
        });
        let provider = Provider::new(Endpoints { zai: base, ..Endpoints::default() }).unwrap();
        Self { fake, provider, dir: tempfile::tempdir().unwrap(), letters: Mutex::default(), when_exhausted: vec![] }
    }

    /// Nothing is kept between two passes but the file, as after a restart.
    async fn pass(&self, now: i64) {
        // The same account under two keys.
        let logins = ["one", "two"].map(|key| Login {
            id: key.into(),
            provider: "zai",
            label: format!("Z.AI ({key})"),
            source: Source::Ready(Access::Zai { token: key.into() }),
        });
        let when_exhausted = self.when_exhausted.clone();
        let settings = Settings { enabled: true, when_exhausted, ..Settings::default() };
        let tell = |text: String, _| {
            self.letters.lock().unwrap().push(text);
            true
        };
        pass(&self.provider, &logins, &settings, &self.dir.path().join("journal.json"), now, tell).await.unwrap();
    }

    fn uses(&self) -> Vec<String> {
        self.fake.lock().unwrap().uses.clone()
    }

    fn letters(&self) -> String {
        self.letters.lock().unwrap().join("\n")
    }
}

#[tokio::test]
async fn a_reset_is_spent_once_in_its_last_hour() {
    let stand = Stand::new(Fake::default()).await;
    stand.pass(END - 30 * HOUR).await;
    stand.pass(END - 29 * HOUR).await;
    assert_eq!(stand.fake.lock().unwrap().lists, 3, "the second key is asked again, the first is not");
    stand.pass(END - HOUR - MINUTE).await;
    assert!(stand.uses().is_empty());
    for minute in [59, 54, 49] {
        stand.pass(END - minute * MINUTE).await;
    }
    assert_eq!(stand.uses().len(), 1);
    assert_eq!(stand.letters().matches("есть недельный сброс").count(), 1, "{}", stand.letters());
    assert_eq!(stand.letters().matches("сброс применён").count(), 1, "{}", stand.letters());
    assert!(!stand.letters().contains("вышел"));
}

#[tokio::test]
async fn a_lost_answer_never_spends_a_second_time() {
    let stand = Stand::new(Fake { lose_answers: 1, ..Fake::default() }).await;
    for minute in [59, 54, 49] {
        stand.pass(END - minute * MINUTE).await;
    }
    assert_eq!(stand.uses().len(), 1);
    assert!(stand.letters().contains("сброс применён"), "{}", stand.letters());
}

#[tokio::test]
async fn a_busy_provider_is_spent_from_the_last_reading() {
    let stand = Stand::new(Fake::default()).await;
    stand.pass(END - 5 * HOUR).await;
    stand.fake.lock().unwrap().busy = true;
    stand.pass(END - 30 * MINUTE).await;
    assert_eq!(stand.uses().len(), 1);
}

#[tokio::test]
async fn an_unreadable_journal_spends_nothing() {
    let stand = Stand::new(Fake::default()).await;
    let path = stand.dir.path().join("journal.json");
    std::fs::write(&path, "{").unwrap();
    let settings = Settings { enabled: true, ..Settings::default() };
    assert!(pass(&stand.provider, &[], &settings, &path, END - MINUTE, |_, _| true).await.is_err());
    assert_eq!(stand.fake.lock().unwrap().lists, 0);
}

#[tokio::test]
async fn a_used_up_limit_spends_the_reset_at_once_only_when_asked_to() {
    let quiet = Stand::new(Fake { weekly_used: 100, ..Fake::default() }).await;
    quiet.pass(END - 50 * HOUR).await;
    assert!(quiet.uses().is_empty());
    let mut stand = Stand::new(Fake { weekly_used: 98, ..Fake::default() }).await;
    stand.when_exhausted = vec!["zai".into()];
    stand.pass(END - 50 * HOUR).await;
    assert!(stand.uses().is_empty());
    stand.fake.lock().unwrap().weekly_used = 99;
    for minute in [10, 15, 20] {
        stand.pass(END - 50 * HOUR + minute * MINUTE).await;
    }
    assert_eq!(stand.uses().len(), 1);
    assert!(stand.letters().contains("сброс применён"), "{}", stand.letters());
}

#[tokio::test]
async fn an_early_spend_checks_the_list_first() {
    let mut stand = Stand::new(Fake::default()).await;
    stand.when_exhausted = vec!["zai".into()];
    stand.pass(END - 50 * HOUR).await;
    *stand.fake.lock().unwrap() = Fake { weekly_used: 100, card_gone: true, ..Fake::default() };
    stand.pass(END - 50 * HOUR + 10 * MINUTE).await;
    assert!(stand.uses().is_empty());
}

/// A look can take a minute and a half, which the last minutes may not have.
#[tokio::test]
async fn a_reset_whose_hour_came_does_not_wait_for_a_look() {
    let mut stand = Stand::new(Fake::default()).await;
    stand.when_exhausted = vec!["zai".into()];
    stand.pass(END - MINUTE).await;
    assert_eq!((stand.uses().len(), stand.fake.lock().unwrap().looks), (1, 0));
}
