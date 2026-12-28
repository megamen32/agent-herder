//! A recovery read of an unconfirmed first send holds the profile's only runner. Live 26.12: one read waited 108 s for a
//! receipt that was not there yet, and about 35 reads of other chats were refused meanwhile.
use super::*;
use tokio::time::{Duration, Instant};

/// The page of the new chat: it has no receipt until `shown`, as the live one answered `cache_miss`.
struct Late { base: Arc<Browser>, shown: AtomicBool, looks: AtomicUsize, clicks: AtomicUsize }

impl BrowserMcp for Late {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let expr = args["params"]["expression"].as_str().unwrap_or("");
        let mut envelope = json!({"origin":"https://chatgpt.com","scope":"a".repeat(64),
            "path":format!("/c/{REMOTE}"),"href":format!("https://chatgpt.com/c/{REMOTE}")});
        if expr.contains("herder.chatgpt.click") { self.clicks.fetch_add(1, Ordering::SeqCst); }
        if expr.starts_with("/* herder.chatgpt.rendered") {
            envelope["value"] = json!({"snapshot":"{}","now":10});
        } else if expr.starts_with("/* herder.chatgpt.receipt") {
            self.looks.fetch_add(1, Ordering::SeqCst);
            if self.shown.load(Ordering::SeqCst) { envelope["value"] = json!({"id":REMOTE,"messageId":"mine-input"}); }
            else { envelope["error"] = json!("cache_miss"); }
        } else if expr.starts_with("/* herder.chatgpt.read") {
            envelope["value"] = json!({"id":REMOTE,"messages":[{"id":"mine-input","role":"user","text":"same"}]});
        } else if expr.contains("location.pathname") {
            envelope["value"] = Value::Null;
        } else {
            return self.base.call(tool, args);
        }
        Ok(json!({"result":{"value":envelope}}))
    }
}

#[test]
fn a_recovery_read_gives_up_long_before_a_fresh_click_would() {
    let now = Instant::now();
    let budget = receipt_read_deadline(now) - now;
    assert_eq!(budget, Duration::from_secs(8));
    assert!(budget < crate::adapters::browser::BROWSER_RPC_TIMEOUT / 4, "other chats of the profile wait for it");
}

#[tokio::test(start_paused = true)]
async fn a_recovery_read_frees_the_profile_soon_and_a_repeat_finds_the_receipt_without_a_second_send() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(Late {
        base: Arc::new(Browser::default()), shown: AtomicBool::new(false), looks: AtomicUsize::new(0), clicks: AtomicUsize::new(0),
    });
    let mut config = config(home.path(), browser.base.clone());
    config.bezbrowser = Some(browser.clone());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.arm_chatgpt(&draft.id, "input", "same", "mine", sessions.anchor.target(), vec![]).unwrap();
    sessions.drafts.uncertain_chatgpt(&draft.id, REMOTE).unwrap();
    let id = config.provider.public_draft(&draft);

    let started = Instant::now();
    assert_eq!(sessions.chatgpt_receipt_messages(&config, &id, "input").await.unwrap(), json!([]));
    let held = started.elapsed();
    assert!(held < Duration::from_secs(15), "the read held the profile for {held:?}");
    assert!(browser.looks.load(Ordering::SeqCst) > 1, "it looked more than once");
    assert_eq!(sessions.drafts.get(&draft.id).unwrap().state, DraftState::Uncertain, "still to be found later");

    browser.shown.store(true, Ordering::SeqCst);
    let rows = sessions.chatgpt_receipt_messages(&config, &id, "input").await.unwrap();
    assert_eq!((rows[0]["id"].as_str(), rows[0]["inputId"].as_str()), (Some("mine-input"), Some("input")));
    assert_eq!(sessions.drafts.get(&draft.id).unwrap().first_message.as_deref(), Some("mine-input"));
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 0, "a recovery never sends");
}
