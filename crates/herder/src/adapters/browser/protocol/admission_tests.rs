//! A send to an ordinary ChatGPT chat whose answer was lost is found after the runner restarts.
use super::*;
use crate::adapters::browser::drafts::DraftStore;
use crate::application::{browser_chat_parent::BrowserMcp, completion::ParentSinkError};
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

const REMOTE: &str = "c0010000-0000-4000-8000-000000000001";

/// A ChatGPT page with one open chat. Each click lands a prompt and shows its receipt.
struct Chat { clicks: AtomicUsize, route: String }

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
                value["value"] = if expr.contains("herder.chatgpt.baseline") { json!([]) }
                    else if expr.contains("herder.chatgpt.click") {
                        self.clicks.fetch_add(1, Ordering::SeqCst);
                        json!(true)
                    }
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
#[test]
fn a_send_whose_answer_was_lost_is_found_after_a_restart_and_never_sent_twice() {
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(|| tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(lost_answer()))
        .unwrap()
        .join()
        .unwrap();
}

async fn lost_answer() {
    let home = tempfile::tempdir().unwrap();
    let route = DraftStore::target_binding("chatgpt", &"a".repeat(64), "fixture", "node", "instance", &format!("conversation/{REMOTE}"));
    let browser = Arc::new(Chat { clicks: AtomicUsize::new(0), route: format!("chatgpt:{route}") });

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
