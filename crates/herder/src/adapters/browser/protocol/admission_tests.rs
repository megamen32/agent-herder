//! A send to an ordinary ChatGPT chat whose answer was lost is found after the runner restarts.
use super::*;
use crate::adapters::browser::drafts::DraftStore;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};

const REMOTE: &str = "c0010000-0000-4000-8000-000000000001";

/// One message of the fake chat.
struct Said { id: String, role: &'static str, text: String }

/// A ChatGPT page with one open chat that already holds a prompt and its answer (or nothing, for a chat without
/// prompts). A click lands the next prompt (`landing`;
/// none: the page lost it) and shows its receipt, except for click number `unreceipted` (0: none), the send whose runner
/// died at its click: that one could not have come back on its own.
struct Chat {
    clicks: AtomicUsize,
    reads: AtomicUsize,
    route: String,
    said: Mutex<Vec<Said>>,
    landing: Mutex<Option<String>>,
    unreceipted: usize,
}

impl Chat {
    fn new(route: String, landing: Option<&str>, unreceipted: usize) -> Self {
        Self {
            clicks: AtomicUsize::new(0),
            reads: AtomicUsize::new(0),
            route,
            said: Mutex::new(vec![
                Said { id: "prior".into(), role: "user", text: "PRIOR".into() },
                Said { id: "answer-0".into(), role: "assistant", text: "an answer".into() },
            ]),
            landing: Mutex::new(landing.map(Into::into)),
            unreceipted,
        }
    }

    fn click(&self) -> Value {
        let n = self.clicks.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(text) = self.landing.lock().unwrap().take() {
            self.said.lock().unwrap().push(Said { id: format!("native-{n}"), role: "user", text });
        }
        json!(true)
    }

    /// Resolves once the page served its click.
    async fn clicked(&self) {
        while self.clicks.load(Ordering::SeqCst) == 0 { tokio::task::yield_now().await; }
    }

    /// What a read of the chat shows.
    fn rows(&self) -> Value {
        self.reads.fetch_add(1, Ordering::SeqCst);
        let said = self.said.lock().unwrap();
        json!({"id":REMOTE,"messages":said.iter()
            .map(|m| json!({"id":m.id,"role":m.role,"text":m.text,"create_time":null,"model":null})).collect::<Vec<_>>()})
    }

    /// The ids of the chat's prompts.
    fn baseline(&self) -> Vec<String> {
        self.said.lock().unwrap().iter().filter(|m| m.role == "user").map(|m| m.id.clone()).collect()
    }
}

impl BrowserMcp for Chat {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        Ok(match tool {
            "browser_tabs" if args["action"] == "list" => json!({
                "browserId":"fixture", "routeLabelsVersion":1, "leases":[],
                "tabs":[{"tabId":404,"windowId":7,"routeKey":self.route,"url":format!("https://chatgpt.com/c/{REMOTE}")}]
            }),
            "browser_tab_claim" => json!({"lease":{"leaseId":"claim"}}),
            "browser_tab_release" => Value::Null,
            // The ring of the page's events: empty, the receipt is read from the page itself.
            "browser_script_events" => json!({"events":[],"next":0}),
            // The sweep of the scripts of closed tabs (a background task): none to delete.
            "browser_script_list" => json!({"value":[]}),
            "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                let expr = args["params"]["expression"].as_str().unwrap();
                if expr.contains("__herderCdpInsertTextTicket") && !expr.starts_with("/* herder.chatgpt.") {
                    return Ok(json!({"result":{"value":true}}));
                }
                let mut value = json!({"origin":"https://chatgpt.com","scope":"a".repeat(64),
                    "href":format!("https://chatgpt.com/c/{REMOTE}"),"path":format!("/c/{REMOTE}")});
                value["value"] = if expr.starts_with("/* herder.chatgpt.read */") { self.rows() }
                    else if expr.contains("herder.chatgpt.activity") { json!({"id":REMOTE,"activity":"idle"}) }
                    else if expr.contains("herder.chatgpt.baseline") { json!(self.baseline()) }
                    else if expr.contains("herder.chatgpt.click") { self.click() }
                    else if expr.contains("herder.chatgpt.receipt") {
                        let clicks = self.clicks.load(Ordering::SeqCst);
                        // Not there yet: a read the runner would retry, for as long as it lives.
                        if clicks == self.unreceipted { json!({"id":REMOTE,"messageId":null}) }
                        else { json!({"id":REMOTE,"messageId":format!("native-{clicks}")}) }
                    }
                    else { json!(true) };
                json!({"result":{"value":value}})
            }
            "browser_cdp" => json!({"result":{"value":true}}),
            _ => panic!("unexpected browser operation: {tool}"),
        })
    }
}

fn chat_config(home: &std::path::Path, browser: Arc<Chat>) -> Config {
    let mut cfg = tests::config(Provider::ChatGpt);
    cfg.identity = crate::adapters::cdp::CdpTargetIdentity {
        node_id: "node".into(), instance_id: "instance".into(),
        browser_context_id: "fixture".into(), target_id: "bezbrowser-anchor".into(),
    };
    cfg.endpoint = "https://chatgpt.com".into();
    cfg.scope = "a".repeat(64);
    cfg.browser_id = Some("fixture".into());
    cfg.bezbrowser_namespace = Some("fixture".into());
    cfg.bezbrowser = Some(browser);
    cfg.home = home.into();
    cfg.cwd = home.into();
    cfg
}

/// One call; the runner's future is large, so it lives on the heap.
async fn call(runner: &mut Runner, method: &str, params: &Value) -> Result<Value, RpcError> {
    Box::pin(serve::Dispatcher::dispatch(runner, method, params)).await
}

/// A runner that just started: nothing of the one before it is in memory.
async fn started(cfg: Config) -> Runner {
    let mut runner = Runner { config: cfg, initialized: false, ready: false, sessions: None, reopen: None, closing: Default::default() };
    call(&mut runner, "initialize", &json!({"harness":"chatgpt","ahapVersion":"0.1"})).await.unwrap();
    call(&mut runner, "init", &json!({})).await.unwrap();
    runner
}

fn send(input: &str, text: &str) -> Value {
    json!({"id":REMOTE,"options":{"inputId":input,"message":text}})
}

/// The runner's calls are deep in a debug build: the scenario runs on a thread with room for them.
fn deep<S: Send + 'static>(scenario: impl FnOnce() -> S + Send + 'static) -> S {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(scenario)
        .unwrap()
        .join()
        .unwrap()
}

#[test]
fn a_send_whose_answer_was_lost_is_found_after_a_restart_and_never_sent_twice() {
    deep(|| tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(lost_answer()));
}

async fn lost_answer() {
    let home = tempfile::tempdir().unwrap();
    let route = DraftStore::target_binding("chatgpt", &"a".repeat(64), "fixture", "node", "instance", &format!("conversation/{REMOTE}"));
    let browser = Arc::new(Chat::new(format!("chatgpt:{route}"), Some("hello"), 0));

    let mut first = started(chat_config(home.path(), browser.clone())).await;
    let lost = call(&mut first, "sendMessage", &send("lost-answer", "hello")).await.unwrap();
    assert_eq!(lost["nativeInputMessageId"], "native-1", "the send itself landed");
    let confirmed = call(&mut first, "getSessionMessages", &json!({"id":REMOTE,"confirmMessageId":"native-1"})).await.unwrap();
    assert_eq!(confirmed[0]["nativeMessageId"], "native-1");
    assert_eq!(confirmed.as_array().unwrap().len(), 1);
    let reads = browser.reads.load(Ordering::SeqCst);
    for malformed in [Value::Null, json!(""), json!(" "), json!(42)] {
        let refused = call(&mut first, "getSessionMessages", &json!({"id":REMOTE,"confirmMessageId":malformed})).await;
        assert_eq!(refused, Err(RpcError::Invalid));
    }
    assert_eq!(browser.reads.load(Ordering::SeqCst), reads, "malformed confirmations do not read history");
    let refused = call(&mut first, "getSessionMessages", &json!({"id":REMOTE,"confirmMessageId":"unknown-fixture-message"})).await;
    assert_eq!(refused, Err(RpcError::Invalid));
    // The answer never reaches herder, and the runner restarts.
    Box::pin(first.closing.shutdown(&mut first.sessions)).await.unwrap();
    drop(first);

    let mut second = started(chat_config(home.path(), browser.clone())).await;
    let reads = browser.reads.load(Ordering::SeqCst);
    let confirmed = call(&mut second, "getSessionMessages", &json!({"id":REMOTE,"confirmMessageId":"native-1"})).await.unwrap();
    assert_eq!(confirmed[0]["nativeMessageId"], "native-1");
    assert_eq!(confirmed.as_array().unwrap().len(), 1);
    assert!(browser.reads.load(Ordering::SeqCst) > reads, "a receipt cache miss consults history");

    let admission = call(&mut second, "getMessageAdmission", &json!({"id":REMOTE,"inputId":"lost-answer"}))
        .await
        .expect("a ChatGPT runner answers the admission of its own sends");
    assert_eq!(admission["state"], "admitted");
    assert_eq!(admission["receipt"]["nativeInputMessageId"], "native-1");
    let rows = call(&mut second, "getSessionMessages", &json!({"id":REMOTE,"recoverInputId":"lost-answer"}))
        .await
        .unwrap();
    assert_eq!((rows[0]["nativeMessageId"].as_str(), rows[0]["inputId"].as_str()), (Some("native-1"), Some("lost-answer")));

    let again = call(&mut second, "sendMessage", &send("lost-answer", "hello")).await.unwrap();
    assert_eq!((again["admission"].as_str(), again["nativeInputMessageId"].as_str()), (Some("accepted"), Some("native-1")));
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1, "the same input is never sent twice");

    let other = call(&mut second, "sendMessage", &send("lost-answer", "another text")).await.unwrap();
    assert_eq!(other["notSubmitted"], true, "another text under a used input is refused, not sent");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);

    let never = call(&mut second, "getMessageAdmission", &json!({"id":REMOTE,"inputId":"never-sent"})).await.unwrap();
    assert_eq!(never["state"], "not_found", "a message this runner never sent is reported as such");
}

/// The runner dies right after its click and before the receipt, and the prompt landed: once a runner is back, one read
/// of the chat settles the send. The same input is never clicked twice.
#[test]
fn a_send_whose_runner_died_after_its_click_is_settled_by_one_read_of_the_chat() {
    deep(|| tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(died_at_click(true, false)));
}

/// The same death, and the prompt never reached the chat: the read proves it, the admission is `not_found`, and the
/// input is sent again.
#[test]
fn a_send_whose_runner_died_before_its_prompt_landed_is_not_found_and_sent_again() {
    deep(|| tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(died_at_click(false, false)));
}

/// The same death in a chat that had no prompt of its own, and the prompt landed: a chat empty before the click is a
/// mark too.
#[test]
fn a_send_into_a_chat_without_prompts_whose_runner_died_is_settled_by_one_read_too() {
    deep(|| tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(died_at_click(true, true)));
}

/// The same, and the prompt never reached the empty chat: `not_found`, and the input is sent again.
#[test]
fn a_send_into_a_chat_without_prompts_that_never_landed_is_not_found_and_sent_again() {
    deep(|| tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(died_at_click(false, true)));
}

/// `blank`: the chat holds no prompt before the send.
async fn died_at_click(landed: bool, blank: bool) {
    let home = tempfile::tempdir().unwrap();
    let route = DraftStore::target_binding("chatgpt", &"a".repeat(64), "fixture", "node", "instance", &format!("conversation/{REMOTE}"));
    let mut chat = Chat::new(format!("chatgpt:{route}"), landed.then_some("hello"), 1);
    if blank { chat.said.lock().unwrap().clear(); }
    let browser = Arc::new(chat);

    let mut first = started(chat_config(home.path(), browser.clone())).await;
    let dying = send("died", "hello");
    // The death: the page clicked, and the runner's call is dropped at its first breath after it. A crash comes the
    // same way: nothing after the click runs, and the journal stays as it was written before the click.
    tokio::select! {
        sent = call(&mut first, "sendMessage", &dying) => panic!("the send came back, the runner did not die: {sent:?}"),
        _ = browser.clicked() => {}
    }
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    drop(first); // no shutdown: the runner is gone with its receipt unread

    let mut second = started(chat_config(home.path(), browser.clone())).await;
    let admission = call(&mut second, "getMessageAdmission", &json!({"id":REMOTE,"inputId":"died"})).await.unwrap();
    if !landed { *browser.landing.lock().unwrap() = Some("hello".into()); }
    let again = call(&mut second, "sendMessage", &send("died", "hello")).await.unwrap();
    let (state, message) = (again["admission"].as_str(), again["nativeInputMessageId"].as_str());
    if landed {
        assert_eq!((admission["state"].as_str(), admission["receipt"]["nativeInputMessageId"].as_str()), (Some("admitted"), Some("native-1")));
        assert_eq!((state, message), (Some("accepted"), Some("native-1")), "answered from the journal, without a click");
        assert_eq!(browser.clicks.load(Ordering::SeqCst), 1, "the same input is never clicked twice");
    } else {
        assert_eq!(admission["state"], "not_found", "the chat shows nothing of the send and is not writing");
        assert_eq!((state, message), (Some("accepted"), Some("native-2")), "a send proven lost is sent again");
        assert_eq!(browser.clicks.load(Ordering::SeqCst), 2);
    }
}
