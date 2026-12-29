//! The lease of a tab stays while a turn runs. bezbrowser relays the events of a page script (`conversation`, `prompt`,
//! `answer`, `done`) only while the tab is leased: a runner that released the tab seconds after the click saw no event
//! of the turn (live 23.12). After a send the lease is kept until the page's own `done` for the chat, or a limit, and
//! then released here, in the background; the send's answer does not wait for it. Operations of the runner that come
//! meanwhile claim the tab again (the same owner gets the same lease) and their release is skipped while it is held.
use super::*;
use std::{collections::HashMap, sync::{Mutex, OnceLock}};

/// How long a turn may keep its tab.
pub(super) const LIMIT: Duration = Duration::from_secs(15 * 60);
/// At most this many tabs of one browser are held at once (a profile holds a dozen tabs).
const MAX_HELD: usize = 8;
#[cfg(not(test))]
const POLL: Duration = Duration::from_secs(2);
#[cfg(test)]
const POLL: Duration = Duration::from_millis(20);

struct Held {
    chat: String,
    since_ms: u64,
    deadline: Instant,
}

fn held() -> &'static Mutex<HashMap<(String, u64), Held>> {
    static HELD: OnceLock<Mutex<HashMap<(String, u64), Held>>> = OnceLock::new();
    HELD.get_or_init(Default::default)
}

/// Pure: what the hold of a turn does next. `done` is whether the ring has a `done` of the chat after the send.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub(super) enum Next {
    Keep,
    Release,
}

pub(super) fn next(done: bool, now: Instant, deadline: Instant) -> Next {
    if done || now >= deadline { Next::Release } else { Next::Keep }
}

/// Pure: a `done` of `chat` at or after `since_ms` (the send), among the ring's events of that chat.
#[cfg(test)]
pub(super) fn done_since(items: &[Value], chat: &str, since_ms: u64) -> bool {
    items.iter().any(|event| {
        event["name"] == "done" && event["data"]["conversationId"] == chat && event["ts"].as_u64().is_some_and(|at| at.saturating_add(2_000) >= since_ms)
    })
}

/// How long after a `done` the hold waits for the stream's own end (`stream_end` or the `answer`): the page's WebSocket often
/// says "turn complete" a second before the stream ends, and the script emits the answer when the stream ends (live 24.12, pro100:
/// the hold released on the `done`, the answer was emitted into the unleased gap and lost).
pub(super) const END_GRACE_MS: u64 = 8_000;

/// Pure: the turn is over for the hold: its `done` is in, and the stream has ended too (an `answer` or `stream_end` of the chat
/// at or after the send, whole), or the grace after the `done` has passed.
pub(super) fn turn_over(items: &[Value], chat: &str, since_ms: u64, now_ms: u64) -> bool {
    let of_send = |name: &'static str| items.iter().filter(move |event| event["name"] == name && event["data"]["conversationId"] == chat && event["ts"].as_u64().is_some_and(|at| at.saturating_add(2_000) >= since_ms));
    let Some(done_at) = of_send("done").filter_map(|event| event["ts"].as_u64()).max() else { return false };
    // `stream_end` proves nothing: it may come before the answer or outlive its loss. A whole answer (or the `silent` list of a
    // turn without text) of this send does.
    of_send("answer").any(|event| event["data"]["complete"] == true) || of_send("silent").next().is_some() || now_ms >= done_at.saturating_add(END_GRACE_MS)
}

pub(super) fn is_held(browser: &str, tab: u64) -> bool {
    held().lock().is_ok_and(|map| map.contains_key(&(browser.to_owned(), tab)))
}

/// Whether a turn of `chat` keeps a tab of this browser. A poll of the runner (a status, a read) must not claim that tab:
/// every claim is a new lease (fence + 1), and the page script's events emitted while the lease changes are lost
/// (live 23.12: the `done` of the leader chat fell into a churn of reads every 0.2–6 s).
pub(in crate::adapters::browser) fn chat_held(browser: &str, chat: &str) -> bool {
    // The one page read that settles a stuck turn is allowed to claim the tab.
    if SETTLING.try_with(|_| ()).is_ok() {
        return false;
    }
    held().lock().is_ok_and(|map| map.iter().any(|((held_browser, _), hold)| held_browser == browser && hold.chat == chat && hold.deadline > Instant::now()))
}

tokio::task_local! {
    static SETTLING: ();
}

/// Runs `work` as the settling read of a stuck turn: `chat_held` says no inside it.
pub(in crate::adapters::browser) async fn settling<F: std::future::Future>(work: F) -> F::Output {
    SETTLING.scope((), work).await
}

/// `chat_held`, and the page's script says the turn runs (its `conversation` event is the last of the chat): only then are
/// polls kept off the tab. A hold whose script is silent (not armed, a fixture) protects nothing: polls go on as before.
pub(in crate::adapters::browser) async fn turn_protected(mcp: Arc<dyn crate::application::browser_chat_parent::BrowserMcp + Send + Sync>, browser: &str, chat: &str) -> bool {
    chat_held(browser, chat) && super::super::ring_turn::of(mcp, browser, chat).await.is_some_and(|(label, at)| protects(label, at, chrono::Utc::now().timestamp_millis().max(0) as u64))
}

/// How long a running turn keeps reads off its tab. A turn whose end was lost and could not be proved must not hide the
/// chat until the hold ends: after this the page is read again, running or not.
const PROTECT_MS: u64 = 5 * 60_000;

/// Pure: a turn with this word, started at `at`, still keeps reads off its tab.
fn protects(label: &str, at: u64, now_ms: u64) -> bool {
    label == "running" && now_ms.saturating_sub(at) < PROTECT_MS
}

fn register(browser: &str, tab: u64, chat: &str, since_ms: u64, now: Instant) -> bool {
    let Ok(mut map) = held().lock() else { return false };
    map.retain(|_, hold| hold.deadline > now);
    let key = (browser.to_owned(), tab);
    if map.contains_key(&key) || map.keys().filter(|(held_browser, _)| held_browser == browser).count() >= MAX_HELD {
        return false;
    }
    map.insert(key, Held { chat: chat.to_owned(), since_ms, deadline: now + LIMIT });
    true
}

/// Test doors: another module's test marks a turn as held without a live connection.
#[cfg(test)]
pub(in crate::adapters::browser) fn hold_for_test(browser: &str, tab: u64, chat: &str) {
    register(browser, tab, chat, 1, Instant::now());
}
#[cfg(test)]
pub(in crate::adapters::browser) fn release_for_test(browser: &str, tab: u64) {
    forget(browser, tab);
}

fn forget(browser: &str, tab: u64) {
    if let Ok(mut map) = held().lock() {
        map.remove(&(browser.to_owned(), tab));
    }
}

impl PageConnection {
    /// Keep this tab's lease until the page says the turn of `chat` (sent at `since_ms`) is done, or the limit.
    /// Fire and forget: the caller goes on, the release happens in the background.
    pub(crate) fn hold_for_turn(&self, chat: &str, since_ms: u64) {
        let Self::Bezbrowser { mcp, browser_id, tab, lease, session_id, .. } = self else { return };
        // The fakes of other tests count the calls they get: only the tests of this module start the background hold.
        if cfg!(test) && !browser_id.starts_with("browser-hold-") {
            return;
        }
        if !register(browser_id, *tab, chat, since_ms, Instant::now()) {
            return;
        }
        let (mcp, browser, tab, chat, session, owner, lease_id) = (mcp.clone(), browser_id.clone(), *tab, chat.to_owned(), session_id.clone(), lease.owner.clone(), lease.id.clone());
        tokio::spawn(async move {
            let mut lease = BezbrowserLease { id: lease_id, owner, expires_at: Instant::now() + LEASE_TTL, user: super::lease_users::LeaseUser::none() };
            loop {
                tokio::time::sleep(POLL).await;
                let (deadline, since) = match held().lock().ok().and_then(|map| map.get(&(browser.clone(), tab)).map(|hold| (hold.deadline, hold.since_ms))) {
                    Some(found) => found,
                    None => return,
                };
                let items = ring_events(mcp.clone(), &browser, &chat).await.unwrap_or_default();
                if next(turn_over(&items, &chat, since, chrono::Utc::now().timestamp_millis().max(0) as u64), Instant::now(), deadline) == Next::Release {
                    forget(&browser, tab);
                    #[cfg(unix)]
                    crate::adapters::browser::idle_tabs::touch(&browser, tab);
                    // An operation of the runner still uses the lease: its own close releases it.
                    if super::lease_users::active(&browser, tab) {
                        return;
                    }
                    if renew_lease(&mcp, &browser, &session, tab, &mut lease).await.is_ok() {
                        let _ = release_tab(mcp.clone(), &browser, tab, &lease.id, ||
                            !is_held(&browser, tab) && !super::lease_users::active(&browser, tab)).await;
                    }
                    return;
                }
                let _ = renew_lease(&mcp, &browser, &session, tab, &mut lease).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHAT: &str = "6b2b8c27-fab0-83e8-84e9-782dd4d8bd0c";

    #[test]
    fn table_a_held_turn_goes_on_until_done_or_the_limit() {
        let now = Instant::now();
        let later = now + Duration::from_secs(1);
        for (done, at, expected) in [(false, now, Next::Keep), (true, now, Next::Release), (false, later + Duration::from_secs(1), Next::Release)] {
            assert_eq!(next(done, at, later), expected);
        }
    }

    #[test]
    fn table_only_a_running_turn_of_the_last_minutes_keeps_reads_away() {
        for (label, now, expected) in [("running", 10, true), ("running", 10 + PROTECT_MS - 1, true), ("running", 10 + PROTECT_MS, false), ("ended", 10, false)] {
            assert_eq!(protects(label, 10, now), expected, "{label} {now}");
        }
    }

    #[test]
    fn table_the_hold_waits_for_the_stream_end_after_a_done_but_not_for_ever() {
        let ev = |name: &str, ts: u64| serde_json::json!({"name": name, "ts": ts, "data": {"conversationId": CHAT}});
        let answer_whole = |ts: u64| serde_json::json!({"name": "answer", "ts": ts, "data": {"conversationId": CHAT, "complete": true}});
        for (items, now, expected) in [
            (vec![], 20_000, false),
            (vec![ev("conversation", 10_000)], 20_000, false),
            // The turn-complete frame came first: the stream (and the answer) is not here yet.
            (vec![ev("done", 19_000)], 20_000, false),
            (vec![ev("done", 19_000)], 19_000 + END_GRACE_MS, true),
            // The stream's end does not prove the answer arrived.
            (vec![ev("done", 19_000), ev("stream_end", 19_500)], 20_000, false),
            (vec![ev("done", 19_000), ev("stream_end", 19_500)], 19_000 + END_GRACE_MS, true),
            (vec![ev("answer", 19_100), ev("done", 19_200)], 20_000, false),
            (vec![answer_whole(19_100), ev("done", 19_200)], 20_000, true),
            (vec![ev("silent", 19_100), ev("done", 19_200)], 20_000, true),
            // An answer without a done does not end it.
            (vec![answer_whole(19_100)], 20_000, false),
        ] {
            assert_eq!(turn_over(&items, CHAT, 9_000, now), expected, "{items:?} at {now}");
        }
    }

    #[test]
    fn only_a_done_of_this_chat_after_the_send_ends_the_hold() {
        let done = |chat: &str, ts: u64| serde_json::json!({"name": "done", "ts": ts, "data": {"conversationId": chat}});
        let other = "6b2b8c27-fab0-83e8-84e9-782dd4d8bd0d";
        assert!(done_since(&[done(CHAT, 10_000)], CHAT, 9_000));
        assert!(done_since(&[done(CHAT, 8_000)], CHAT, 9_000), "the clocks' slack of two seconds");
        assert!(!done_since(&[done(CHAT, 1_000)], CHAT, 9_000), "a done of an older turn");
        assert!(!done_since(&[done(other, 10_000)], CHAT, 9_000));
        assert!(!done_since(&[], CHAT, 9_000));
    }

    #[test]
    fn a_chat_is_held_only_in_the_browser_and_for_the_chat_whose_turn_keeps_the_tab() {
        let now = Instant::now();
        assert!(register("browser-hold-chat", 5, CHAT, 5, now));
        assert!(chat_held("browser-hold-chat", CHAT));
        assert!(!chat_held("browser-hold-chat", "6b2b8c27-fab0-83e8-84e9-782dd4d8bd0d"), "another chat");
        assert!(!chat_held("browser-hold-other", CHAT), "another browser");
        forget("browser-hold-chat", 5);
        assert!(!chat_held("browser-hold-chat", CHAT), "released");
    }

    #[tokio::test]
    async fn the_settling_read_of_a_stuck_turn_may_claim_a_held_tab() {
        let now = Instant::now();
        assert!(register("browser-hold-settle", 6, CHAT, 5, now));
        assert!(chat_held("browser-hold-settle", CHAT));
        assert!(!settling(async { chat_held("browser-hold-settle", CHAT) }).await);
        assert!(chat_held("browser-hold-settle", CHAT), "only inside the scope");
        forget("browser-hold-settle", 6);
    }

    #[test]
    fn a_tab_is_held_once_and_a_busy_profile_holds_no_more_than_the_cap() {
        let now = Instant::now();
        assert!(register("browser-hold-test", 1, CHAT, 5, now));
        assert!(is_held("browser-hold-test", 1));
        assert!(!register("browser-hold-test", 1, CHAT, 5, now), "already held");
        forget("browser-hold-test", 1);
        assert!(!is_held("browser-hold-test", 1));
        for tab in 100..100 + MAX_HELD as u64 {
            assert!(register("browser-hold-cap", tab, CHAT, 5, now));
        }
        assert!(!register("browser-hold-cap", 999, CHAT, 5, now), "over the cap");
        for tab in 100..100 + MAX_HELD as u64 {
            forget("browser-hold-cap", tab);
        }
        assert!(register("browser-hold-expiry", 7, CHAT, 5, now - LIMIT - Duration::from_secs(1)), "registered in the past");
        assert!(register("browser-hold-expiry", 8, CHAT, 5, now), "an expired hold is dropped on the next registration");
        assert!(!is_held("browser-hold-expiry", 7));
        forget("browser-hold-expiry", 8);
    }

    struct Ring {
        events: Mutex<Vec<Value>>,
        calls: Mutex<Vec<String>>,
        refuse_release_once: std::sync::atomic::AtomicBool,
    }
    impl crate::application::browser_chat_parent::BrowserMcp for Ring {
        fn call(&self, tool: &str, args: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
            crate::adapters::browser::schema_check::assert_valid(tool, &args);
            self.calls.lock().unwrap().push(tool.to_owned());
            if tool == "browser_tab_release" && self.refuse_release_once.swap(false, std::sync::atomic::Ordering::Relaxed) {
                return Err(crate::application::completion::ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: None, message: "FIXTURE_TEMPORARY".into() });
            }
            Ok(match tool {
                "browser_script_events" => json!({"events": self.events.lock().unwrap().clone(), "next": self.events.lock().unwrap().len()}),
                "browser_tab_claim" => json!({"lease": {"leaseId": "lease-1"}}),
                _ => Value::Null,
            })
        }
    }

    fn connection(mcp: Arc<Ring>, browser: &str, tab: u64) -> PageConnection {
        PageConnection::Bezbrowser {
            mcp,
            browser_id: browser.into(),
            session_id: "session".into(),
            tab,
            lease: BezbrowserLease { id: "lease-1".into(), owner: "herder-chatgpt".into(), expires_at: Instant::now() + LEASE_TTL, user: super::lease_users::LeaseUser::none() },
            created: false,
            reusable: false,
            identity: crate::adapters::cdp::CdpTargetIdentity { node_id: "n".into(), instance_id: "i".into(), browser_context_id: browser.into(), target_id: format!("bezbrowser-tab-{tab}") },
        }
    }

    /// The runner's own operations release the tab the moment they finish; while a turn runs that must not end the lease
    /// (the page script's events need it). The hold ends it when the page says the turn is done.
    #[tokio::test]
    async fn a_held_tab_keeps_its_lease_through_other_releases_until_the_page_says_done() {
        let ring = Arc::new(Ring { events: Mutex::new(vec![]), calls: Mutex::new(vec![]), refuse_release_once: std::sync::atomic::AtomicBool::new(true) });
        let page = connection(ring.clone(), "browser-hold-live", 77);
        page.hold_for_turn(CHAT, 1_000);
        assert!(is_held("browser-hold-live", 77));
        // Another operation of the runner finishes with the tab.
        connection(ring.clone(), "browser-hold-live", 77).close_checked().await.unwrap();
        assert!(!ring.calls.lock().unwrap().iter().any(|tool| tool == "browser_tab_release"), "released while the turn runs");
        // The turn ends: the page's `done` arrives.
        ring.events.lock().unwrap().push(json!({"name": "done", "ts": 5_000, "data": {"conversationId": CHAT, "reason": "turn_complete"}}));
        for _ in 0..200 {
            if ring.calls.lock().unwrap().iter().filter(|tool| *tool == "browser_tab_release").count() == 2 { break; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(ring.calls.lock().unwrap().iter().filter(|tool| *tool == "browser_tab_release").count(),2,"the hold must retry one refused release");
        assert!(!is_held("browser-hold-live", 77));
        // Free again: an ordinary release goes through.
        connection(ring.clone(), "browser-hold-live", 77).close().await;
        assert_eq!(ring.calls.lock().unwrap().iter().filter(|tool| *tool == "browser_tab_release").count(),3);
    }
}
