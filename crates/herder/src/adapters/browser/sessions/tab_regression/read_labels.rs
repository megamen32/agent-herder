//! A synthetic browser retains a read tab and its label independently of runner memory.
use super::*;
use std::sync::Mutex;

#[derive(Default)]
struct ReadBrowser {
    created: AtomicBool,
    label: Mutex<Option<String>>,
}
impl BrowserMcp for ReadBrowser {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let href = format!("https://chatgpt.com/c/{REMOTE}");
        Ok(match tool {
            "browser_tabs" if args["action"] == "list" => json!({
                "routeLabelsVersion":1, "leases":[],
                "tabs":if self.created.load(Ordering::SeqCst) {
                    vec![json!({"tabId":91,"windowId":7,"url":href,"routeKey":self.label.lock().unwrap().clone()})]
                } else { vec![] }
            }),
            "browser_tabs" if args["action"] == "create" => {
                self.created.store(true, Ordering::SeqCst);
                json!({"tab":{"tabId":91},"lease":{"leaseId":"read-lease"},"sessionId":"session"})
            }
            "browser_tab_claim" => json!({"lease":{"leaseId":"read-claimed"},"sessionId":"session"}),
            "browser_tab_label_set" => {
                assert_eq!(args["tabId"],91);
                *self.label.lock().unwrap() = args["routeKey"].as_str().map(str::to_owned);
                json!({"bound":true})
            }
            "browser_cdp" if args["method"] == "Runtime.evaluate" => json!({"result":{"value":{
                "origin":"https://chatgpt.com","scope":"a".repeat(64),"path":format!("/c/{REMOTE}"),"href":href
            }}}),
            "browser_cdp" => json!({}),
            "browser_script_list" => json!({"value":[]}),
            "browser_script_events" => json!({"events":[],"next":0}),
            "browser_script_save" | "browser_script_delete" => json!({"armed":false}),
            "browser_tab_release" => Value::Null,
            _ => panic!("unexpected browser operation {tool}: {args}"),
        })
    }
}

#[tokio::test]
async fn a_read_tab_has_durable_identity_even_without_runner_memory() {
    let home = tempfile::tempdir().unwrap();
    let browser = Arc::new(ReadBrowser::default());
    let mut config = config(home.path(), Arc::new(Browser::default()));
    config.browser_id = Some("read-label-fixture".into());
    config.bezbrowser = Some(browser.clone());
    let page = super::super::completed::open_chat_tab(&config, REMOTE).await.unwrap();
    assert!(browser.created.load(Ordering::SeqCst));
    let label = browser.label.lock().unwrap().clone();
    // The browser survives a killed runner, so its own label must exist before memory can be recovered.
    assert!(label.as_ref().is_some_and(|key| key.starts_with("chatgpt:")), "read tab lacks durable route label: {label:?}");
    page.release().await;
}
