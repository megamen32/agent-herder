//! A bound chat whose tab is gone, or whose page has no data: boundary tests with a fake browser.
use super::*;

/// A bound chat whose tab is gone: the profile lists no tab, a new tab shows the chat once it is
/// navigated there. Tab 1 is the anchor (a home page that says nothing about the chat).
pub(super) struct NoTab {
    created: AtomicUsize,
    navigated: std::sync::Mutex<std::collections::HashSet<u64>>,
    pub(super) clicks: AtomicUsize,
    last_click: AtomicUsize,
    broken_tab: AtomicUsize,
    broken_baselines: AtomicUsize,
    all_editors_unavailable: AtomicBool,
    anchor_key: String,
    /// How many readiness probes of a new tab say "still loading" (the home page has no composer yet).
    loading_probes: AtomicUsize,
    probes: AtomicUsize,
    /// The profile also has a tab showing the chat; its first prompt is this text.
    chat_tab_says: std::sync::Mutex<Option<String>>,
    /// The chat's page failed to load its own data: the baseline misses until the page is reloaded.
    needs_reload: std::sync::atomic::AtomicBool,
    /// The site answered the page's own request for the chat with 429.
    limited: std::sync::atomic::AtomicBool,
    /// The page says "We couldn't open this chat" and has no editor until its button is pressed.
    not_opened: std::sync::atomic::AtomicBool,
    /// The site refuses the chat to the page that was loaded again: from then on it is `not_opened`.
    reload_fails: std::sync::atomic::AtomicBool,
    keep_broken: std::sync::atomic::AtomicBool,
    /// The tab that shows the chat cannot tell its activity (the page is not readable).
    unreadable: std::sync::atomic::AtomicBool,
    reloads: AtomicUsize,
    /// Somebody closed this tab while the runner held it.
    anchor_closed: AtomicUsize,
    /// A script was evaluated in the other tab of the chat.
    asked_777: std::sync::atomic::AtomicBool,
    released_777: AtomicBool,
}

impl BrowserMcp for NoTab {
    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError> {
        let tab = args["tabId"].as_u64().unwrap_or(0);
        let broken = self.broken_tab.load(Ordering::SeqCst) as u64;
        let on_chat = self.navigated.lock().unwrap().contains(&tab) || tab == 777 || (broken != 0 && tab == broken);
        let closed = self.anchor_closed.load(Ordering::SeqCst) as u64;
        if closed != 0 && tab == closed {
            return Err(ParentSinkError { code: "browser_chat_tool_error", message: "TAB_NOT_FOUND".into(), retry_at: None, retry_after_ms: None });
        }
        self.asked_777.fetch_or(tool == "browser_cdp" && tab == 777, Ordering::SeqCst);
        self.released_777.fetch_or(tool == "browser_tab_release" && tab == 777, Ordering::SeqCst);
        Ok(match tool {
            // The one tab the profile has: a blank home page (the anchor).
            "browser_tabs" if args["action"] == "list" => json!({"browserId":args["browserId"],"routeLabelsVersion":1,"leases":[],
                "tabs":std::iter::once(json!({"tabId":1,"windowId":7,"routeKey":self.anchor_key,"url":"https://chatgpt.com/"})).filter(|_| closed != 1)
                    .chain(self.chat_tab_says.lock().unwrap().as_ref().map(|_| json!({"tabId":777,"windowId":7,"url":format!("https://chatgpt.com/c/{REMOTE}")})))
                    .chain((broken != 0).then(|| json!({"tabId":broken,"windowId":7,"url":format!("https://chatgpt.com/c/{REMOTE}")}))).collect::<Vec<_>>()}),
            "browser_tabs" if args["action"] == "create" => {
                let tab = self.created.fetch_add(1, Ordering::SeqCst) as u64 + 100;
                json!({"tab":{"tabId":tab},"lease":{"leaseId":format!("lease-{tab}")}})
            }
            "browser_tabs" => json!({"closed":true}),
            // The tab the chat was bound to was closed.
            "browser_tab_claim" if tab == 404 => return Err(ParentSinkError { code: "browser_chat_tool_error", message: "TAB_NOT_FOUND".into(), retry_at: None, retry_after_ms: None }),
            "browser_tab_claim" => json!({"lease":{"leaseId":"lease-claim"}}),
            "browser_cdp" if args["method"] == "Runtime.evaluate" => {
                let expr = args["params"]["expression"].as_str().unwrap();
                if expr.contains("__herderCdpInsertTextTicket") && !expr.starts_with("/* herder.chatgpt.") {
                    return Ok(json!({"result":{"value":true}}));
                }
                let path = if on_chat { format!("/c/{REMOTE}") } else { "/".to_owned() };
                let mut value = json!({"origin":"https://chatgpt.com","scope":"a".repeat(64),
                    "href":format!("https://chatgpt.com{path}"),"path":path});
                if expr.starts_with("(()=>{location.assign(") {
                    self.navigated.lock().unwrap().insert(tab);
                    return Ok(json!({"result":{"value":true}}));
                }
                if expr.contains("location.reload") {
                    self.reloads.fetch_add(1, Ordering::SeqCst);
                    self.not_opened.fetch_or(self.reload_fails.load(Ordering::SeqCst), Ordering::SeqCst);
                    self.needs_reload.store(self.keep_broken.load(Ordering::SeqCst), Ordering::SeqCst);
                    return Ok(json!({"result":{"value":true}}));
                }
                if expr.contains("herder.chatgpt.baseline") && self.needs_reload.load(Ordering::SeqCst) {
                    return Ok(json!({"result":{"value":{"origin":"https://chatgpt.com","scope":"a".repeat(64),"error":"cache_miss"}}}));
                }
                if expr.contains("herder.open-again look") {
                    return Ok(json!({"result":{"value":{"path":path,"pending":true,"messages":false,"buttons":[self.not_opened.load(Ordering::SeqCst) as u8]}}}));
                }
                if expr.contains("herder.open-again press") {
                    return Ok(json!({"result":{"value":self.not_opened.swap(false, Ordering::SeqCst)}}));
                }
                if expr.contains("herder.chatgpt.baseline") && broken != 0 && tab == broken { self.broken_baselines.fetch_add(1, Ordering::SeqCst); }
                if expr.contains("herder.chatgpt.baseline") && (self.not_opened.load(Ordering::SeqCst) || (broken != 0 && tab == broken) || self.all_editors_unavailable.load(Ordering::SeqCst)) {
                    return Ok(json!({"result":{"value":{"origin":"https://chatgpt.com","scope":"a".repeat(64),"error":"preflight","blocker":"editor_unavailable"}}}));
                }
                if expr.contains("herder.page-limited") {
                    return Ok(json!({"result":{"value":self.limited.load(Ordering::SeqCst)}}));
                }
                if expr.contains("herder.first-prompt") {
                    let said = self.chat_tab_says.lock().unwrap().clone();
                    return Ok(json!({"result":{"value": said.map(|text| json!({"id":"msg-first","text":text}).to_string())}}));
                }
                if expr.contains("herder.open-ready") {
                    let seen = self.probes.fetch_add(1, Ordering::SeqCst);
                    let ready = seen >= self.loading_probes.load(Ordering::SeqCst);
                    return Ok(json!({"result":{"value":json!({"path": if ready { "/" } else { "/chat" }, "editor": ready}).to_string()}}));
                }
                value["value"] = if expr.contains("herder.chatgpt.opened") { json!(on_chat) }
                    else if expr.contains("herder.chatgpt.open") {
                        // The page refuses to leave a home that has no composer yet.
                        if self.probes.load(Ordering::SeqCst) < self.loading_probes.load(Ordering::SeqCst) + 1 && self.loading_probes.load(Ordering::SeqCst) > 0 {
                            return Ok(json!({"result":{"value":{"origin":"https://chatgpt.com","scope":"a".repeat(64),"error":"preflight"}}}));
                        }
                        self.navigated.lock().unwrap().insert(tab); json!(true)
                    }
                    else if expr.contains("herder.chatgpt.activity") {
                        json!({"id":REMOTE,"activity": if on_chat && !self.unreadable.load(Ordering::SeqCst) { "idle" } else { "unknown" }})
                    }
                    else if expr.starts_with("/* herder.chatgpt.recovery */") {
                        json!({"id":REMOTE,"status":"failed","turnId":"failed-turn","inputItemId":"recovery-input","startedAtMs":1000})
                    }
                    else if expr.starts_with("/* herder.chatgpt.read */") && on_chat
                        && self.chat_tab_says.lock().unwrap().as_ref().is_some_and(|s| s.starts_with("fixture-recovery-")) {
                        let exact=self.chat_tab_says.lock().unwrap().as_deref()==Some("fixture-recovery-parent");
                        json!({"id":REMOTE,"messages":[{"id":if exact {"recovery-input"} else {"other-input"},"role":"user","text":"synthetic","create_time":null,"model":null}]})
                    }
                    else if expr.starts_with("/* herder.chatgpt.read */") && closed != 0
                        && self.navigated.lock().unwrap().contains(&tab) {
                        json!({"id":REMOTE,"messages":[]})
                    }
                    else if expr.contains("herder.chatgpt.baseline") { json!([]) }
                    else if expr.contains("herder.chatgpt.click") { self.clicks.fetch_add(1, Ordering::SeqCst); self.last_click.store(tab as usize, Ordering::SeqCst); json!(true) }
                    else if expr.contains("herder.chatgpt.receipt") { json!({"id":REMOTE,"messageId":"receipt"}) }
                    else if expr == "location.href" { json!(format!("https://chatgpt.com{path}")) }
                    else { json!(true) };
                json!({"result":{"value":value}})
            }
            "browser_cdp" => json!({"result":{"value":true}}),
            _ => Value::Null,
        })
    }
}

pub(super) fn no_tab_config(home: &std::path::Path, name: &str) -> (Config, Arc<NoTab>) {
    let mut config = config(home, Arc::new(Browser::default()));
    config.browser_id = Some(name.into());
    let route = DraftStore::target_binding("chatgpt", &config.scope, "fixture", "node", "instance", "anchor");
    let browser = Arc::new(NoTab { created: AtomicUsize::new(0), navigated: Default::default(), clicks: AtomicUsize::new(0), last_click: Default::default(), broken_tab: Default::default(), broken_baselines: Default::default(), all_editors_unavailable: Default::default(), anchor_key: format!("chatgpt:{route}"), loading_probes: AtomicUsize::new(0), probes: AtomicUsize::new(0), chat_tab_says: Default::default(), needs_reload: Default::default(), limited: Default::default(), not_opened: Default::default(), reload_fails: Default::default(), keep_broken: Default::default(), unreadable: Default::default(), reloads: AtomicUsize::new(0), anchor_closed: AtomicUsize::new(0), asked_777: Default::default(), released_777:Default::default() });
    config.bezbrowser = Some(browser.clone());
    (config, browser)
}

pub(super) fn bound_draft(config: &Config) -> String {
    let store = Sessions::store(config);
    let draft = store.create("fixture").unwrap();
    store.begin(&draft.id).unwrap();
    store.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    config.provider.public_draft(&draft)
}

#[tokio::test]
async fn a_bound_chat_without_a_tab_is_reported_unknown_but_openable_and_a_read_opens_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-activity");
    let id = bound_draft(&config);
    let mut sessions = Sessions::for_request(&config, &id, false).await.unwrap();
    let row = sessions.get(&config, &id).await.unwrap();
    assert_eq!(row["status"], "unknown", "{row}");
    assert_eq!(row["meta"]["noOpenTab"], true, "the delivery side must be told the chat is only closed: {row}");
    assert_eq!(browser.created.load(Ordering::SeqCst), 0, "a status read never opens a tab");
    sessions.close().await;
}

#[tokio::test]
async fn a_message_to_a_bound_chat_without_a_tab_opens_the_chat_in_a_new_tab_and_sends() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-send");
    let id = bound_draft(&config);
    let mut sessions = Sessions::for_request(&config, &id, true).await.unwrap();
    let receipt = sessions.send(&config, &id, "followup", "hello", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    sessions.close().await;
}

/// A tab that shows the chat but carries no route label of ours (a read tab, a tab opened by hand) is not what the
/// conversation resolver picks, so every send used to open one more tab for the same chat (two tabs per role chat on
/// maha, one of them on ChatGPT's "failed to open this chat" page, 22.12). The open tab is used.
#[tokio::test]
async fn a_send_to_a_chat_that_a_tab_already_shows_uses_that_tab_and_opens_none() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-dup");
    *browser.chat_tab_says.lock().unwrap() = Some("hello".into());
    let id = bound_draft(&config);
    let mut sessions = Sessions::for_request(&config, &id, true).await.unwrap();
    let receipt = sessions.send(&config, &id, "followup", "hello", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    assert_eq!(browser.created.load(Ordering::SeqCst), 0, "the chat has a tab: no second one");
    sessions.close().await;
}

/// The runner keeps one `Sessions` for its whole life: a send to a chat nobody has open arrives at it
/// after an earlier request has already set it up (the other tests build one for the request).
#[tokio::test]
async fn a_running_runner_sends_to_a_bound_chat_without_a_tab_too() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-running");
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    let id = config.provider.public_draft(&draft);
    let receipt = sessions.send(&config, &id, "followup", "hello", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    assert_eq!(browser.created.load(Ordering::SeqCst), 1, "one tab for the chat");
    sessions.close().await;
}

/// The runner lives for days and its anchor is an ordinary tab: when somebody closed it, every later send was refused
/// (`browser_scope_check_failed`) until the runner was restarted.
#[tokio::test]
async fn a_running_runner_whose_anchor_tab_was_closed_still_sends() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-anchor-closed");
    let id = bound_draft(&config);
    let mut sessions = Sessions::for_request(&config, &id, true).await.unwrap();
    let anchor = sessions.anchor.target().strip_prefix("bezbrowser-tab-").unwrap().parse().unwrap();
    browser.anchor_closed.store(anchor, Ordering::SeqCst);
    let receipt = sessions.send(&config, &id, "followup", "hello", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    sessions.close().await;
}

#[tokio::test]
async fn a_new_tab_that_has_not_loaded_its_composer_yet_is_waited_for_before_the_chat_is_opened() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-loading");
    browser.loading_probes.store(3, Ordering::SeqCst);
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    let id = config.provider.public_draft(&draft);
    let receipt = sessions.send(&config, &id, "followup", "hello", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    assert!(browser.probes.load(Ordering::SeqCst) >= 4, "the tab was probed until its composer was there");
    sessions.close().await;
}

#[tokio::test]
async fn an_uncertain_first_send_is_bound_to_the_open_tab_whose_first_prompt_is_its_text() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-bind");
    *browser.chat_tab_says.lock().unwrap() = Some("hello  there".into());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.arm_chatgpt(&draft.id, "input", "hello there", "ticket", "bezbrowser-tab-1", vec![]).unwrap();
    sessions.drafts.uncertain(&draft.id).unwrap();
    assert!(sessions.retry_binding(&config, &draft.id).await, "bound by what the open tab says");
    let bound = sessions.drafts.get(&draft.id).unwrap();
    assert_eq!(bound.remote_id.as_deref(), Some(REMOTE));
    sessions.close().await;
}

#[tokio::test]
async fn a_tab_that_opens_with_other_text_binds_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-bind-other");
    *browser.chat_tab_says.lock().unwrap() = Some("something else".into());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.arm_chatgpt(&draft.id, "input", "hello there", "ticket", "bezbrowser-tab-1", vec![]).unwrap();
    sessions.drafts.uncertain(&draft.id).unwrap();
    assert!(!sessions.retry_binding(&config, &draft.id).await);
    assert!(sessions.drafts.get(&draft.id).unwrap().remote_id.is_none());
    sessions.close().await;
}

#[tokio::test]
async fn a_draft_is_described_from_the_store_alone_while_the_runner_is_busy_with_a_write() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-local");
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.arm_chatgpt(&draft.id, "input", "hello", "ticket", "bezbrowser-tab-1", vec![]).unwrap();
    sessions.drafts.uncertain(&draft.id).unwrap();
    let id = config.provider.public_draft(&draft);
    let created = browser.created.load(Ordering::SeqCst);
    let row = Sessions::local_row(&config, &id).unwrap();
    assert_eq!(row["status"], "unknown", "{row}");
    assert_eq!(row["id"], id.as_str());
    assert_eq!(browser.created.load(Ordering::SeqCst), created, "no tab is touched");
    assert!(matches!(Sessions::local_row(&config, REMOTE), Err(RpcError::Unavailable)), "a remote chat needs its tab");
    sessions.close().await;
}

#[tokio::test]
async fn the_activity_of_a_chat_is_read_from_an_open_tab_that_shows_it() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-shown");
    *browser.chat_tab_says.lock().unwrap() = Some("hello".into());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    let id = config.provider.public_draft(&draft);
    let created = browser.created.load(Ordering::SeqCst);
    let row = sessions.get(&config, &id).await.unwrap();
    assert_eq!(row["status"], "idle", "a tab shows the chat, so its page is asked: {row}");
    assert_ne!(row["meta"]["noOpenTab"], true);
    assert_eq!(browser.created.load(Ordering::SeqCst), created, "a status read opens nothing");
    sessions.close().await;
}

/// A status read while a write holds the runner is answered from the store: a bound chat must say it is openable there
/// too, or the delivery side refuses it for an unknown activity for as long as the runner is busy (an autopilot ask
/// to a role chat during another chat's send: `delivery_refused / activity_unknown`).
#[tokio::test]
async fn the_busy_runner_answer_for_a_bound_chat_says_it_is_openable() {
    let home = tempfile::tempdir().unwrap();
    let (config, _browser) = no_tab_config(home.path(), "no-tab-busy-row");
    let id = bound_draft(&config);
    let row = Sessions::local_row(&config, &id).unwrap();
    assert_eq!(row["status"], "unknown", "{row}");
    assert_eq!(row["meta"]["noOpenTab"], true, "{row}");
}

/// A tab shows the chat but its page cannot tell the activity: the delivery side must not refuse the chat for an
/// unknown activity (the send's own preflight still refuses a busy chat), so it is reported as openable.
#[tokio::test]
async fn a_chat_whose_open_tab_cannot_tell_its_activity_is_reported_openable_not_refused() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-unreadable");
    *browser.chat_tab_says.lock().unwrap() = Some("hello".into());
    browser.unreadable.store(true, Ordering::SeqCst);
    let mut sessions = Sessions::open(&config).await.unwrap();
    let id = bound_draft(&config);
    let row = sessions.get(&config, &id).await.unwrap();
    assert_eq!(row["status"], "unknown", "{row}");
    assert_eq!(row["meta"]["noOpenTab"], true, "fail open: an unreadable tab does not refuse the delivery: {row}");
    sessions.close().await;
}

/// The long receipt read of an uncertain first send (the caller repeats it for as long as the draft is
/// unbound) must not keep the chat from being bound by what an open tab shows.
#[tokio::test]
async fn the_receipt_read_of_an_uncertain_send_binds_it_by_the_open_tab_instead_of_waiting() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-receipt");
    *browser.chat_tab_says.lock().unwrap() = Some("hello there".into());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.arm_chatgpt(&draft.id, "input", "hello there", "ticket", "bezbrowser-tab-1", vec![]).unwrap();
    sessions.drafts.uncertain(&draft.id).unwrap();
    let id = config.provider.public_draft(&draft);
    let started = std::time::Instant::now();
    let rows = sessions.chatgpt_receipt_messages(&config, &id, "input").await.unwrap();
    assert!(started.elapsed() < std::time::Duration::from_secs(5), "it did not wait out the confirmation");
    assert_eq!(rows[0]["inputId"], "input", "{rows}");
    assert_eq!(sessions.drafts.get(&draft.id).unwrap().remote_id.as_deref(), Some(REMOTE));
    sessions.close().await;
}

/// A runner crash after the click must recover the persisted pre-click boundary read-only.
#[tokio::test]
async fn crash_between_click_and_receipt_recovers_without_a_second_click() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-crash-window");
    *browser.chat_tab_says.lock().unwrap() = Some("hello there".into());
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    // The chat had no prompts of its own before the click; a boundary id would exclude the landing
    // chat from the binding search (`fresh`), which is why the first take of this test never bound.
    sessions.drafts.arm_chatgpt(&draft.id, "input", "hello there", "ticket", "bezbrowser-tab-1", vec![]).unwrap();
    // Clicked, receipt never came: the runner leaves the draft uncertain, as every sibling does.
    sessions.drafts.uncertain(&draft.id).unwrap();
    // The outer fake has accepted the click, then the runner disappears before receipt.
    browser.clicks.store(1, Ordering::SeqCst);
    let id = config.provider.public_draft(&draft);
    sessions.close().await;

    // The recovery of a crashed send reads; a send-capable open is refused for an unbound uncertain draft.
    let mut restarted = Sessions::for_request(&config, &id, false).await.unwrap();
    assert!(matches!(restarted.drafts.get(&draft.id).unwrap().state, DraftState::Uncertain));
    let rows = restarted.chatgpt_receipt_messages(&config, &id, "input").await.unwrap();
    assert!(!rows.as_array().unwrap().is_empty(), "persisted boundary settles present");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1, "recovery never clicks again");
    restarted.close().await;
}

/// The page of an open chat tab failed to load its own data (its query is in error), so a send finds no
/// state to compare with. Our own request is not an option; the page loads the chat itself when reloaded.
#[tokio::test]
async fn a_send_into_a_tab_whose_page_has_no_data_reloads_the_page_once_and_goes_on() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-reload");
    *browser.chat_tab_says.lock().unwrap() = Some("hello".into());
    browser.needs_reload.store(true, Ordering::SeqCst);
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-777").unwrap();
    let id = config.provider.public_draft(&draft);
    let receipt = sessions.send(&config, &id, "followup", "hello again", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(browser.reloads.load(Ordering::SeqCst), 1, "reloaded once");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    sessions.close().await;
}

/// Live pro100, 26.12: the page herder loaded again said "We couldn't open this chat"; the send waited 20 s for an editor
/// and was refused, and only the next send pressed the page's "Try again".
#[tokio::test]
async fn a_page_that_cannot_open_its_chat_after_our_reload_is_asked_to_try_again_in_the_same_send() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-reload-unopened");
    *browser.chat_tab_says.lock().unwrap() = Some("hello".into());
    browser.needs_reload.store(true, Ordering::SeqCst);
    browser.reload_fails.store(true, Ordering::SeqCst);
    let id = bound_draft(&config);
    let mut sessions = Sessions::for_request(&config, &id, true).await.unwrap();
    let receipt = sessions.send(&config, &id, "followup", "hello again", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!(browser.reloads.load(Ordering::SeqCst), 1, "reloaded once");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
    sessions.close().await;
}

#[tokio::test]
async fn a_page_that_stays_without_data_refuses_the_send_after_one_reload_and_sends_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-reload-stuck");
    *browser.chat_tab_says.lock().unwrap() = Some("hello".into());
    browser.needs_reload.store(true, Ordering::SeqCst);
    // The reload does not cure it in this fixture: the flag is set again by every baseline.
    browser.keep_broken.store(true, Ordering::SeqCst);
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-777").unwrap();
    let id = config.provider.public_draft(&draft);
    let receipt = sessions.send(&config, &id, "followup", "hello again", &[], None, None).await;
    assert!(receipt.is_err(), "a page without data is refused, not guessed");
    assert_eq!(browser.clicks.load(Ordering::SeqCst), 0);
    sessions.close().await;
}

/// A read of a chat nobody has open uses a new tab too: its `open` is refused (`open_not_home`) while the tab is
/// still on its way from `/chat` to the home page, so the read waits for the composer like a send does.
#[tokio::test]
async fn a_read_of_a_chat_without_a_tab_waits_for_the_new_tab_before_opening_the_chat() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-read-wait");
    browser.loading_probes.store(3, Ordering::SeqCst);
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    let id = config.provider.public_draft(&draft);
    let _ = sessions.messages(&config, &id, 10).await;
    assert_eq!(browser.navigated.lock().unwrap().len(), 1, "the chat was opened once the tab was ready");
    assert!(browser.probes.load(Ordering::SeqCst) >= 4);
    sessions.close().await;
}

/// An account that resumes its last Dot opens every new tab on `/dots/…`: the tab never becomes a home page with a
/// composer, the page script refuses to leave it, and the chat has to be opened by navigating the tab.
#[tokio::test]
async fn a_new_tab_that_never_becomes_a_home_page_is_navigated_to_the_chat_directly() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-dot-home");
    browser.loading_probes.store(1_000_000, Ordering::SeqCst);
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
    let id = config.provider.public_draft(&draft);
    let _ = sessions.messages(&config, &id, 10).await;
    assert_eq!(browser.navigated.lock().unwrap().len(), 1, "the chat was opened by navigating the tab");
    sessions.close().await;
}

/// A chat herder knows only from the account's own list: read or answered on request, it gets a tab of its own; the tab
/// the runner holds (somebody's home page) stays where it is.
#[tokio::test]
async fn a_chat_known_only_from_the_list_is_read_and_answered_in_a_tab_of_its_own() {
    for sending in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let (config, browser) = no_tab_config(home.path(), if sending { "listed-send" } else { "listed-read" });
        crate::adapters::browser::seen_chats::list_for_test(&config, REMOTE);
        let id = format!("chatgpt::{REMOTE}");
        let row = Sessions::untouched_row(&config, &id).await.expect("told from the list");
        assert_eq!((row["id"].as_str(), row["meta"]["noOpenTab"].as_bool()), (Some(id.as_str()), Some(true)));
        let mut sessions = Sessions::open_read_only(&config).await.unwrap();
        assert_eq!(browser.created.load(Ordering::SeqCst), 0, "neither the list nor the row opens a tab");
        if sending {
            assert_eq!(sessions.send(&config, &id, "followup", "hello", &[], None, None).await.unwrap(), "receipt");
            assert_eq!(browser.clicks.load(Ordering::SeqCst), 1);
        } else {
            let _ = sessions.messages(&config, &id, 10).await;
        }
        assert_eq!(browser.created.load(Ordering::SeqCst), 1, "sending={sending}");
        assert!(!browser.navigated.lock().unwrap().contains(&1), "the anchor is not taken to the chat");
        sessions.close().await;
    }
}

/// Live 25.12.2026 23:48: "We couldn't open this chat", the page's own request had got 429. herder did not see it and went
/// on opening old chats for its callbacks, three a minute, so the account stayed limited.
#[tokio::test(start_paused = true)]
async fn a_429_of_the_page_itself_silences_the_round_over_old_chats() {
    use super::super::read_gap::{Asker, asked_by, book};
    for (name, limited) in [("page-limited", true), ("page-only-slow", false)] {
        let home = tempfile::tempdir().unwrap();
        let (config, browser) = no_tab_config(home.path(), name);
        browser.limited.store(limited, Ordering::SeqCst);
        let mut sessions = Sessions::open(&config).await.unwrap();
        let draft = sessions.drafts.create("fixture").unwrap();
        sessions.drafts.begin(&draft.id).unwrap();
        sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-404").unwrap();
        let id = config.provider.public_draft(&draft);
        assert!(asked_by(Asker::Background, sessions.messages(&config, &id, 10)).await.is_err(), "{name}: the page shows no chat");
        let in_five_minutes = chrono::Utc::now().timestamp_millis() as u64 + 300_000;
        let next = asked_by(Asker::Background, async { book(name, "another-old-chat", in_five_minutes) }).await;
        assert_eq!(next.is_err(), limited, "{name}: {next:?}");
        assert_eq!(book(name, "asked-for", in_five_minutes + 61_000), Ok(()), "{name}: somebody who asked is not held back");
        sessions.close().await;
    }
}

/// Live 25.12.2026 23:25: four sends into such a page were refused with `chatgpt_editor_unavailable`, 41 s each. The reload
/// meant for it never ran: the draft guard needs an editor to look at.
#[tokio::test]
async fn a_send_into_a_page_that_could_not_open_its_chat_presses_try_again_and_goes_on() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-not-opened");
    *browser.chat_tab_says.lock().unwrap() = Some("hello".into());
    browser.not_opened.store(true, Ordering::SeqCst);
    let mut sessions = Sessions::open(&config).await.unwrap();
    let draft = sessions.drafts.create("fixture").unwrap();
    sessions.drafts.begin(&draft.id).unwrap();
    sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-777").unwrap();
    let id = config.provider.public_draft(&draft);
    let receipt = sessions.send(&config, &id, "followup", "hello again", &[], None, None).await;
    assert_eq!(receipt.unwrap(), "receipt");
    assert_eq!((browser.reloads.load(Ordering::SeqCst), browser.clicks.load(Ordering::SeqCst)), (0, 1), "sent once, nothing reloaded");
    sessions.close().await;
}

#[tokio::test]
async fn closing_the_anchor_of_a_bound_chat_uses_only_the_tab_that_shows_it() {
    for restored in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let name = if restored { "anchor-restored-by-chrome" } else { "anchor-needs-restoration" };
        let (config, browser) = no_tab_config(home.path(), name);
        let mut sessions = Sessions::open(&config).await.unwrap();
        let draft = sessions.drafts.create("fixture").unwrap();
        sessions.drafts.begin(&draft.id).unwrap();
        let anchor = sessions.anchor.target().to_owned();
        sessions.drafts.bind(&draft.id, REMOTE, "input", &anchor).unwrap();
        let id = config.provider.public_draft(&draft);
        let anchor = anchor.strip_prefix("bezbrowser-tab-").unwrap().parse().unwrap();
        browser.anchor_closed.store(anchor, Ordering::SeqCst);

        if restored {
            *browser.chat_tab_says.lock().unwrap() = Some("fixture-recovery-parent".into());
        }
        let rows = sessions.messages(&config, &id, 10).await.unwrap();
        assert_eq!(rows.as_array().unwrap().len(), if restored { 1 } else { 0 });

        let created = browser.created.load(Ordering::SeqCst);
        if restored {
            assert!(browser.asked_777.load(Ordering::SeqCst));
            assert_eq!(created, 0, "Chrome restored the route: no extra tab");
        } else {
            assert_eq!(created, 1, "only the chat tab, not a replacement blank anchor");
            assert_eq!(browser.navigated.lock().unwrap().len(), 1, "the new tab was sent to the chat");
        }
        sessions.close().await;
    }
}

/// Every read of a chat asked the tab kept for its running turn, even after somebody closed that tab: the answer came from
/// the last stream for good, although another tab showed the chat (found by the stand, 26.12).
#[tokio::test]
async fn a_read_after_the_kept_tab_was_closed_goes_to_another_tab_of_the_chat() {
    let home = tempfile::tempdir().unwrap();
    let (config, browser) = no_tab_config(home.path(), "no-tab-writer-closed");
    let id = bound_draft(&config);
    let mut sessions = Sessions::for_request(&config, &id, false).await.unwrap();
    sessions.writer = Some((REMOTE.to_owned(), Page::attach(&config, "bezbrowser-tab-8").await.unwrap()));
    let _ = sessions.messages_for_remote(&config, REMOTE, &id, 12).await;
    assert_eq!(sessions.writer.as_ref().map(|(_, page)| page.target()), Some("bezbrowser-tab-8"), "a living tab is kept");
    browser.anchor_closed.store(8, Ordering::SeqCst);
    *browser.chat_tab_says.lock().unwrap() = Some("hello".into());
    let _ = sessions.messages_for_remote(&config, REMOTE, &id, 12).await;
    assert!(sessions.writer.is_none(), "the closed tab is let go");
    assert!(browser.asked_777.load(Ordering::SeqCst), "the tab that shows the chat is asked");
    sessions.close().await;
}


#[tokio::test]
async fn recovery_reads_failed_boundary_and_exact_parent_only_in_the_mounted_chat() {
    for (name, shown) in [("recovery-mounted",Some("fixture-recovery-parent")),("recovery-wrong-parent",Some("fixture-recovery-other")),("recovery-closed",None)] {
        let home = tempfile::tempdir().unwrap();
        let (config, browser) = no_tab_config(home.path(), name);
        let id = format!("chatgpt::{REMOTE}");
        let mut sessions = Sessions::open_read_only(&config).await.unwrap();
        *browser.chat_tab_says.lock().unwrap() = shown.map(str::to_owned);
        let boundary = sessions.recovery_boundary(&config, &id).await;
        match shown {
            Some("fixture-recovery-parent") => {
                assert_eq!(boundary.unwrap(), json!({"id":id,"status":"failed","turnId":"failed-turn","inputItemId":"recovery-input","startedAtMs":1000}));
                assert!(browser.asked_777.load(Ordering::SeqCst), "recovery must read the mounted chat");
            }
            Some(_) => assert!(matches!(boundary,Err(RpcError::Unavailable)), "a different parent cannot prove recovery"),
            None => assert_eq!(boundary.unwrap(), Value::Null),
        }
        assert_eq!(browser.released_777.load(Ordering::SeqCst),shown.is_some(),"a temporary lease is released even on a wrong parent");
        assert_eq!(browser.created.load(Ordering::SeqCst), 0, "recovery never creates a tab");
        assert_eq!(browser.clicks.load(Ordering::SeqCst), 0, "boundary read never clicks");
        sessions.close().await;
    }
}


/// The saved same-chat tab never draws an editor, but a second tab already shows the chat.
#[tokio::test(start_paused = true)]
async fn definite_editor_refusal_uses_another_tab_before_any_input() {
    for (name, mounted, all_broken, clicked, created) in [("other-tab-pre-input", true, false, 777, 0), ("new-tab-pre-input", false, false, 100, 1), ("both-tabs-pre-input", false, true, 0, 1)] {
        let home = tempfile::tempdir().unwrap();
        let (config, browser) = no_tab_config(home.path(), name);
        browser.broken_tab.store(888, Ordering::SeqCst);
        browser.all_editors_unavailable.store(all_broken, Ordering::SeqCst);
        if mounted { *browser.chat_tab_says.lock().unwrap() = Some("fixture first".into()); }
        let mut sessions = Sessions::open(&config).await.unwrap();
        let draft = sessions.drafts.create("fixture").unwrap();
        sessions.drafts.begin(&draft.id).unwrap();
        sessions.drafts.bind(&draft.id, REMOTE, "input", "bezbrowser-tab-888").unwrap();
        let id = config.provider.public_draft(&draft);
        let result = sessions.send(&config, &id, "followup", "synthetic message", &[], None, None).await;
        let expected = if all_broken { Err(BrowserSubmitError::Refused(crate::adapters::browser::Refusal::Editor)) } else { Ok("receipt".into()) };
        assert_eq!(result, expected, "{name}: at most one alternate attempt");
        assert_eq!(browser.clicks.load(Ordering::SeqCst), usize::from(!all_broken));
        assert_eq!(browser.last_click.load(Ordering::SeqCst), clicked);
        assert_eq!(browser.created.load(Ordering::SeqCst), created);
        sessions.close().await;
        if !all_broken {
            let previous_wait = browser.broken_baselines.load(Ordering::SeqCst);
            let mut restarted = Sessions::for_request(&config, &id, true).await.unwrap();
            assert_eq!(restarted.send(&config, &id, "second-followup", "second synthetic message", &[], None, None).await, Ok("receipt".into()));
            assert_eq!(browser.broken_baselines.load(Ordering::SeqCst), previous_wait, "second send must not wait for the broken editor after restart");
            assert_eq!(browser.clicks.load(Ordering::SeqCst), 2);
            assert_eq!(browser.last_click.load(Ordering::SeqCst), clicked);
            assert_eq!(browser.created.load(Ordering::SeqCst), created);
            restarted.close().await;
        }
    }
}
