//! Blank home tabs of herder that nothing names any more: boundary test of the sweep with a fake browser.
//! Record of server-100, 30.12 07:49 MSK: 36 tabs at `https://chatgpt.com/` without a label, a lease or a record; the lease
//! history of the bridge named herder as the first holder of every one, and none was ever closed.
use super::*;
use std::{collections::{BTreeMap, BTreeSet}, sync::Mutex, time::Duration};
use super::super::super::{idle_tabs, tab_open, tab_room};

const HOUR: u64 = 60 * 60 * 1000;
const HERDER: &str = "owner/client:herder-chatgpt-pro100-srv";
const OTHER: &str = "owner/client:less-mail-archive";

struct Blank {
    open: Mutex<BTreeSet<u64>>,
    closed: Mutex<Vec<u64>>,
    /// First holder of a tab and how long ago its last lease event was.
    history: BTreeMap<u64, (&'static str, u64)>,
    typed: BTreeSet<u64>,
    leased: BTreeSet<u64>,
}

impl BrowserMcp for Blank {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let tab = args["tabId"].as_u64().unwrap_or(0);
        let expr = args["params"]["expression"].as_str().unwrap_or("");
        Ok(match tool {
            "browser_tabs" if args["action"] == "list" => {
                let tabs: Vec<_> = self.open.lock().unwrap().iter()
                    .map(|id| json!({"tabId":id,"windowId":1,"url":"https://chatgpt.com/","leased":self.leased.contains(id)})).collect();
                json!({"routeLabelsVersion":1,"tabs":tabs,"leases":[]})
            }
            "browser_tabs" if args["action"] == "close" => {
                self.open.lock().unwrap().remove(&tab);
                self.closed.lock().unwrap().push(tab);
                json!({"closed":true})
            }
            "browser_tab_history" => match self.history.get(&tab) {
                Some((first, ago)) => {
                    let at = chrono::Utc::now().timestamp_millis() as u64 - ago;
                    json!({"tabId":tab,"everLeased":true,"holders":[first, OTHER],"firstAt":at,"last":{"at":at,"event":"acquire"}})
                }
                None => json!({"tabId":tab,"everLeased":false,"holders":[]}),
            },
            "browser_tab_claim" => json!({"lease":{"leaseId":"lease-claim"}}),
            "browser_cdp" if expr.contains("data-chatgpt-selection-message-id") => {
                let typed = if self.typed.contains(&tab) { 106 } else { 0 };
                json!({"result":{"value":{"marker":null,"href":"https://chatgpt.com/","role":null,"id":null,
                    "editors":[typed],"files":0,"stop":[],"user":false}}})
            }
            "browser_cdp" => json!({"result":{"value":{"origin":"https://chatgpt.com","scope":"a".repeat(64),"path":"/","href":"https://chatgpt.com/"}}}),
            _ => Value::Null,
        })
    }
}

/// A profile of blank tabs nobody used for an hour, under its own browser id (the clock of uses belongs to the process).
fn profile(home: &std::path::Path, browser_id: &str, history: &[(u64, &'static str, u64)], typed: &[u64], leased: &[u64]) -> (Config, Arc<Blank>) {
    let ids: BTreeSet<u64> = history.iter().map(|(id, _, _)| *id).collect();
    for id in &ids { idle_tabs::used_before(browser_id, *id, Duration::from_secs(600)); }
    let browser = Arc::new(Blank {
        open: Mutex::new(ids), closed: Mutex::default(),
        history: history.iter().filter(|(_, first, _)| !first.is_empty()).map(|(id, first, ago)| (*id, (*first, *ago))).collect(),
        typed: typed.iter().copied().collect(), leased: leased.iter().copied().collect(),
    });
    let mut config = config(home, Arc::new(Browser::default()));
    config.bezbrowser = Some(browser.clone());
    config.browser_id = Some(browser_id.to_owned());
    (config, browser)
}

async fn sweeps(config: &Config, browser: &Blank, times: usize) -> Vec<u64> {
    for _ in 0..times { tab_room::sweep(config).await; }
    browser.closed.lock().unwrap().clone()
}

#[tokio::test]
async fn forgotten_blank_tabs_of_herder_close_and_every_other_blank_tab_stays() {
    let home = tempfile::tempdir().unwrap();
    let history = [
        (1, HERDER, HOUR), (2, HERDER, HOUR), // typed text: kept, and must not stand in the way of the rest
        (3, HERDER, HOUR), (4, HERDER, HOUR), (5, HERDER, HOUR),
        (6, OTHER, HOUR), // opened by another agent
        (7, "", 0),       // nobody ever leased it: a person's
        (8, HERDER, HOUR), // leased right now
        (9, HERDER, 60_000), // used a minute ago
    ];
    let (config, browser) = profile(home.path(), "blank-tabs", &history, &[1, 2], &[8]);
    assert_eq!(sweeps(&config, &browser, 4).await, vec![3, 4, 5]);
}

#[tokio::test]
async fn a_blank_tab_of_an_unsent_draft_stays_for_a_day() {
    for (browser_id, ago, closed) in [("blank-draft-new", 23 * HOUR, vec![]), ("blank-draft-old", 25 * HOUR, vec![5])] {
        let home = tempfile::tempdir().unwrap();
        let (config, browser) = profile(home.path(), browser_id, &[(5, HERDER, ago)], &[], &[]);
        let draft = Sessions::store(&config).create("never sent").unwrap();
        tab_open::memory(&config).unwrap().remember_tab(&draft.id, 5).unwrap();
        assert_eq!(sweeps(&config, &browser, 1).await, closed, "{browser_id}");
    }
}
