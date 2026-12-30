//! A send to an ordinary ChatGPT chat whose answer was lost is found after the runner restarts.
use super::*;
use crate::adapters::browser::drafts::DraftStore;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use std::sync::{Arc, Mutex, atomic::{AtomicUsize, Ordering}};

const REMOTE: &str = "c0010000-0000-4000-8000-000000000001";
/// What the page says when it kills the runner: right after its click, before the receipt.
const DIED: &str = "the runner died at its click";

/// One message of the fake chat.
struct Said { id: String, role: &'static str, text: String }

/// A ChatGPT page with one open chat that already holds a prompt and its answer. A click lands the next prompt (`landing`;
/// none: the page lost it) and shows its receipt. With `dies_at_click` the runner dies right after its click.
struct Chat {
    clicks: AtomicUsize,
    route: String,
    said: Mutex<Vec<Said>>,
    landing: Mutex<Option<String>>,
    dies_at_click: bool,
}

impl Chat {
    fn new(route: String, landing: Option<&str>, dies_at_click: bool) -> Self {
        Self {
            clicks: AtomicUsize::new(0),
            route,
            said: Mutex::new(vec![
                Said { id: "prior".into(), role: "user", text: "PRIOR".into() },
                Said { id: "answer-0".into(), role: "assistant", text: "an answer".into() },
            ]),
            landing: Mutex::new(landing.map(Into::into)),
            dies_at_click,
        }
    }

    fn click(&self) -> Value {
        let n = self.clicks.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(text) = self.landing.lock().unwrap().take() {
            self.said.lock().unwrap().push(Said { id: format!("native-{n}"), role: "user", text });
        }
        if self.dies_at_click { panic!("{DIED}"); }
        json!(true)
    }

    /// What a read of the chat shows.
    fn rows(&self) -> Value {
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
                        json!({"id":REMOTE,"messageId":format!("native-{}", self.clicks.load(Ordering::SeqCst))})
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
    let browser = Arc::new(Chat::new(format!("chatgpt:{route}"), Some("hello"), false));

    let mut first = started(chat_config(home.path(), browser.clone())).await;
    let lost = call(&mut first, "sendMessage", &send("lost-answer", "hello")).await.unwrap();
    assert_eq!(lost["nativeInputMessageId"], "native-1", "the send itself landed");
    // The answer never reaches herder, and the runner restarts.
    Box::pin(first.closing.shutdown(&mut first.sessions)).await.unwrap();
    drop(first);

    let mut second = started(chat_config(home.path(), browser.clone())).await;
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
    deep(|| tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(died_at_click(true)));
}

/// The same death, and the prompt never reached the chat: the read proves it, the admission is `not_found`, and the
/// input is sent again.
#[test]
fn a_send_whose_runner_died_before_its_prompt_landed_is_not_found_and_sent_again() {
    deep(|| tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(died_at_click(false)));
}

async fn died_at_click(landed: bool) {
    use std::{future::FutureExt, panic::AssertUnwindSafe};
    let home = tempfile::tempdir().unwrap();
    let route = DraftStore::target_binding("chatgpt", &"a".repeat(64), "fixture", "node", "instance", &format!("conversation/{REMOTE}"));
    let browser = Arc::new(Chat::new(format!("chatgpt:{route}"), landed.then_some("hello"), true));

    let mut first = started(chat_config(home.path(), browser.clone())).await;
    let death = AssertUnwindSafe(call(&mut first, "sendMessage", &send("died", "hello"))).catch_unwind().await;
    assert_eq!(death.err().and_then(|payload| payload.downcast::<&str>().ok().copied()), Some(DIED));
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
