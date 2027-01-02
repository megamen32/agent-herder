//! A classifier's first answer can be read by its canonical conversation id.
use super::*;
use std::sync::Mutex;

const PROMPT: &str = "Which kind of work is fixture?\nThis item of a to-do list goes to an AI model.";

struct Classifier {
    base: Arc<Browser>,
    closed: Mutex<Vec<u64>>,
    busy: bool,
}

impl BrowserMcp for Classifier {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let tab = args["tabId"].as_u64().unwrap_or(0);
        let path = if tab == 7 || tab == 8 { format!("/c/{REMOTE}") } else { "/".into() };
        let href = format!("https://chatgpt.com{path}");
        let expr = args["params"]["expression"].as_str().unwrap_or("");
        match tool {
            "browser_tabs" if args["action"] == "list" => {
                let closed = self.closed.lock().unwrap();
                let tabs = [1, 7, 8].into_iter().filter(|id| !closed.contains(id))
                    .map(|id| json!({"tabId":id,"windowId":1,"leased":false,
                        "url": if id == 1 { "https://chatgpt.com/".into() } else { format!("https://chatgpt.com/c/{REMOTE}") },
                        "title":"Classify work fixture"})).collect::<Vec<_>>();
                Ok(json!({"tabs":tabs,"leases":[]}))
            }
            "browser_tabs" if args["action"] == "close" => {
                assert_eq!(tab, 7, "only the exact admitted tab may close");
                self.closed.lock().unwrap().push(tab);
                Ok(json!({"closed":true}))
            }
            "browser_cdp" if expr.contains("data-chatgpt-selection-message-id") => Ok(json!({"result":{"value":{
                "origin":"https://chatgpt.com","href":href,"role":"assistant","id":"answer",
                "marker":null,"editors":[0],"files":0,"stop":[self.busy],"user":false
            }}})),
            "browser_cdp" if expr.starts_with("/* herder.chatgpt.read") => Ok(json!({"result":{"value":{
                "origin":"https://chatgpt.com","scope":"a".repeat(64),"value":{"id":REMOTE,"messages":[
                    {"id":"original","role":"user","text":PROMPT},
                    {"id":"answer","role":"assistant","text":"none","phase":"final","completionStatus":"finished_successfully","endTurn":true}
                ]}
            }}})),
            "browser_cdp" if expr == "({origin:location.origin,path:location.pathname,href:location.href})" =>
                Ok(json!({"result":{"value":{"origin":"https://chatgpt.com","path":path,"href":href}}})),
            "browser_cdp" if expr.contains("herder.chatgpt.activity") =>
                Ok(json!({"result":{"value":{"origin":"https://chatgpt.com","scope":"a".repeat(64),"value":{"id":REMOTE,"activity":"idle"}}}})),
            _ => self.base.call(tool, args),
        }
    }
}

#[tokio::test]
async fn canonical_classification_read_closes_only_its_exact_finished_tab() {
    for (canonical, busy) in [(true, false), (false, false), (true, true)] {
        let home = tempfile::tempdir().unwrap();
        let browser = Arc::new(Classifier { base: Arc::new(Browser::default()), closed: Mutex::default(), busy });
        let mut config = config(home.path(), browser.base.clone());
        config.browser_id = Some(format!("classification-fixture-{canonical}-{busy}"));
        config.bezbrowser = Some(browser.clone());
        let anchor = Page::attach(&config, "bezbrowser-tab-1").await.unwrap();
        let mut sessions = Sessions::with_anchor(&config, anchor).unwrap();
        let draft = sessions.drafts.create("fixture").unwrap();
        sessions.drafts.begin(&draft.id).unwrap();
        sessions.drafts.arm_chatgpt(&draft.id, "input", PROMPT, "ticket", "bezbrowser-tab-7", vec![]).unwrap();
        sessions.drafts.bind(&draft.id, REMOTE, "original", "bezbrowser-tab-7").unwrap();
        super::super::super::tab_open::memory(&config).unwrap().remember_tab("anchor", 1).unwrap();
        sessions.writer = Some((REMOTE.into(), Page::attach(&config, "bezbrowser-tab-7").await.unwrap()));
        let id = if canonical { format!("chatgpt::{REMOTE}") } else { config.provider.public_draft(&draft) };
        let rows = sessions.messages(&config, &id, 10).await.unwrap();
        assert_eq!(rows[1]["id"], "answer");
        assert_eq!(rows[1]["_herder_index"]["completionStatus"], "finished_successfully");
        assert_eq!(browser.closed.lock().unwrap().as_slice(), if busy { &[][..] } else { &[7][..] },
            "canonical={canonical}, busy={busy}: anchor and user's copy must stay");
        sessions.close().await;
    }
}
