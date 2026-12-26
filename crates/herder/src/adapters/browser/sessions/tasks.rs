//! The tasks of a ChatGPT Dot as sessions of their own (`dottask_…`, see `chatgpt/dot_tasks.rs`). They live on the page of
//! their Dot: a read or a send uses the Dot's tab, and the list of them is looked at there now and then. The page loads
//! everything itself; it is only opened and closed where a person would do it.
use super::super::seen_chats::{self, Chats, Seen};
use super::*;
use crate::adapters::chatgpt::{dot_tasks, dots};
use std::{collections::HashMap, sync::Mutex};

/// A Dot is looked at again after this; one whose tab was busy, sooner.
const LOOK_AGAIN_MS: u64 = 30 * 60_000;
const LOOK_RETRY_MS: u64 = 3 * 60_000;

/// What the account's lists say about the task `remote`; `None` for a chat, a Dot and a task nobody listed.
pub(super) fn known(config: &Config, remote: &str) -> Option<Seen> {
    if !dot_tasks::is_session(remote) {
        return None;
    }
    seen_chats::known(config).remove(remote).filter(|seen| seen.task.is_some())
}

/// The session whose tab answers for `id`: the Dot of a task, `id` itself for everything else.
pub(in crate::adapters::browser) fn tab_of(config: &Config, id: &str) -> String {
    let task = match config.provider.parse_id(id) {
        Ok(SessionId::Remote(remote)) => known(config, remote).and_then(|seen| seen.task),
        _ => None,
    };
    task.map_or_else(|| id.to_owned(), |task| config.provider.public_route(&task.dot))
}

/// Pure over the id: a task is read and written; it has no turn to cancel, no branch and no draft of its own.
pub(in crate::adapters::browser) fn refuses(config: &Config, id: &str, method: &str) -> bool {
    matches!(config.provider.parse_id(id), Ok(SessionId::Remote(remote)) if dot_tasks::is_session(remote)) && !matches!(method, "getSessionMessages" | "sendMessage")
}

/// Pure: which Dots are due for a look at `now`, given when each is due next.
fn due(chats: &Chats, next: &HashMap<String, u64>, now: u64) -> Vec<String> {
    chats.keys().filter(|id| dots::is_session(id) && next.get(*id).is_none_or(|at| *at <= now)).cloned().collect()
}

/// Pure: when a Dot whose look ended at `now` with `found` is looked at next. Only a busy tab is worth a soon retry: a page that
/// failed would be opened, and ask the site, over and over.
fn next_look(found: Result<usize, &str>, now: u64) -> u64 {
    now + if found == Err(BUSY) { LOOK_RETRY_MS } else { LOOK_AGAIN_MS }
}

static NEXT: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

fn schedule(dot: &str, at: u64) {
    NEXT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default().insert(dot.to_owned(), at);
}

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

// The existing task look supplies display evidence independently of native
// activity, which is still used for send/stop/recovery decisions.
type DisplayKey = (std::path::PathBuf, String, String, String, String, String);
#[derive(Default)]
struct DisplayCache {
    observed: HashMap<DisplayKey, (u64, BrowserActivity)>,
    sending: HashMap<DisplayKey, usize>,
    looking: HashMap<DisplayKey, u128>,
    generation: u128,
}
static DISPLAY: std::sync::LazyLock<Mutex<DisplayCache>> = std::sync::LazyLock::new(Default::default);

fn display_key(config: &Config, dot: &str) -> DisplayKey {
    (config.home.clone(), config.scope.clone(), config.identity.node_id.clone(), config.identity.instance_id.clone(),
        config.identity.browser_context_id.clone(), dot.to_owned())
}

/// One authorized look owns a unique generation only while it is in flight.
struct DisplayLook { key: DisplayKey, generation: u128 }
impl DisplayLook {
    fn begin(config: &Config, dot: &str) -> Self {
        let key = display_key(config, dot);
        let mut cache = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
        cache.observed.remove(&key);
        cache.generation = cache.generation.checked_add(1).expect("display look generation exhausted");
        let generation = cache.generation;
        cache.looking.insert(key.clone(), generation);
        Self { key, generation }
    }

    fn finish(&self, activity: BrowserActivity) {
        let now = now_ms();
        let mut cache = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
        if cache.looking.get(&self.key) != Some(&self.generation) { return; }
        cache.looking.remove(&self.key);
        cache.observed.retain(|_, (at, _)| now.checked_sub(*at).is_some_and(|age| age < LOOK_AGAIN_MS));
        if activity == BrowserActivity::Unknown || cache.sending.contains_key(&self.key) { return; }
        if cache.observed.len() >= 1024 && let Some(oldest) = cache.observed.iter().min_by_key(|(_, (at, _))| *at).map(|(key, _)| key.clone()) {
            cache.observed.remove(&oldest);
        }
        cache.observed.insert(self.key.clone(), (now, activity));
    }
}
impl Drop for DisplayLook {
    fn drop(&mut self) {
        let mut cache = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
        if cache.looking.get(&self.key) == Some(&self.generation) {
            cache.looking.remove(&self.key);
        }
    }
}

pub(super) fn decorate(config: &Config, dot: &str, row: &mut Value) {
    if config.provider != Provider::ChatGpt || !dots::is_session(dot) { return; }
    let key = display_key(config, dot);
    let cache = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
    let observation = cache.observed.get(&key).filter(|(at, _)| now_ms().checked_sub(*at).is_some_and(|age| age < LOOK_AGAIN_MS))
        .filter(|_| !cache.sending.contains_key(&key));
    row["meta"]["dotDisplayActivity"] = json!(match observation.map_or(BrowserActivity::Unknown, |(_, activity)| *activity) {
        BrowserActivity::Busy => "running", BrowserActivity::Idle => "idle", BrowserActivity::Unknown => "unknown",
    });
    if let Some((at, _)) = observation {
        row["meta"]["dotDisplayObservedAtMs"] = json!(at);
    }
}

/// Do not let a stale task list mark a room idle during or after a send.
pub(super) struct DisplaySend(DisplayKey);
impl Drop for DisplaySend {
    fn drop(&mut self) {
        let mut cache = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = cache.sending.get_mut(&self.0) {
            *count -= 1;
            if *count == 0 { cache.sending.remove(&self.0); }
        }
        cache.observed.remove(&self.0);
        cache.looking.remove(&self.0);
    }
}
pub(super) fn display_send(config: &Config, dot: &str) -> Option<DisplaySend> {
    if config.provider != Provider::ChatGpt || !dots::is_session(dot) { return None; }
    let key = display_key(config, dot);
    let mut cache = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
    cache.observed.remove(&key);
    cache.looking.remove(&key);
    *cache.sending.entry(key.clone()).or_default() += 1;
    Some(DisplaySend(key))
}

/// Look at the tasks of the Dots that are due, behind the answer of a listing: in the tab that shows the Dot, or in the one
/// tab that reads use. One look per account in `LOOK_AGAIN_MS`, however many tasks there are.
pub(super) fn look_behind(config: &Config, chats: &Chats) {
    if config.provider != Provider::ChatGpt || config.bezbrowser.is_none() {
        return;
    }
    let now = now_ms();
    let dots = due(chats, NEXT.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_default(), now);
    if dots.is_empty() {
        return;
    }
    // Booked before the look: the next listing does not start another one.
    dots.iter().for_each(|dot| schedule(dot, now + LOOK_RETRY_MS));
    let config = config.clone();
    tokio::spawn(async move {
        for dot in dots {
            // A failed/interrupted look cannot leave a previous idle observation.
            let observation = DisplayLook::begin(&config, &dot);
            let found = look(&config, &dot, &observation).await;
            crate::adapters::chatgpt::diag_emit(&format!("chatgpt dot tasks looked at: {}", found.map_or_else(|why| format!("no ({why})"), |count| count.to_string())));
            schedule(&dot, next_look(found, now_ms()));
        }
    });
}

const BUSY: &str = "tab_busy";

async fn look(config: &Config, dot: &str, observation: &DisplayLook) -> Result<usize, &'static str> {
    let answer = match completed::mounted_page(config, dot).await.map_err(|_| BUSY)? {
        Some(mut page) => {
            let answer = tasks_on(&mut page, dot).await;
            page.release().await;
            answer
        }
        None => {
            let shown = dot.to_owned();
            completed::with_opened_tab(config, dot, "tasks", move |page| Box::pin(async move { tasks_on(page, &shown).await })).await
        }
    };
    match answer {
        Ok(answer) => {
            observation.finish(dot_tasks::display_activity(&answer));
            Ok(seen_chats::take_in_tasks(config, dot, &answer))
        },
        // Another read had the turn.
        Err(RpcError::Paused(..)) => Err(BUSY),
        Err(_) => Err("page_failed"),
    }
}

async fn tasks_on(page: &mut Page, dot: &str) -> Result<Value, RpcError> {
    match page {
        Page::ChatGpt(reader) => reader.dot_task_list(dot).await?.ok_or(RpcError::Unavailable),
        _ => Err(RpcError::Unsupported),
    }
}

impl Sessions {
    /// The transcript of a task, from the page of its Dot. Fail open: when the page cannot show it, what the list said.
    pub(super) async fn task_messages(&mut self, config: &Config, remote: &str, seen: &Seen, session: &str, limit: usize) -> Result<Value, RpcError> {
        let task = seen.task.as_ref().ok_or(RpcError::Missing)?;
        // Opening a task makes the page ask the site: spread over the profile like the reads in a tab of ours, which book themselves.
        let profile = config.browser_id.as_deref().unwrap_or_default();
        let mounted = completed::tab_showing(config, &task.dot).await.is_some();
        if mounted {
            read_gap::book(profile, remote, now_ms()).map_err(|wait| RpcError::Paused("local_read_pause", wait))?;
        }
        let read = self.read_messages_for_remote(config, (&task.dot, &dot_tasks::place(task)), session, limit).await;
        if mounted {
            read_gap::settle(profile, remote, read.is_ok());
        }
        match read {
            Ok(rows) => Ok(rows),
            Err(error @ (RpcError::Paused(..) | RpcError::RateLimited(_))) => Err(error),
            Err(error) => {
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt dot task told from the list: {error:?}"));
                Ok(Value::Array(super::super::port::chatgpt_values(vec![dot_tasks::card(remote, seen.title.as_deref(), seen.at_ms, task)], session, limit)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_observation_is_scoped_and_send_invalidates_only_display() {
        let config = Config {
            provider: Provider::ChatGpt,
            identity: crate::adapters::cdp::CdpTargetIdentity {node_id:"n".into(),instance_id:"i".into(),
                browser_context_id:"c".into(),target_id:"t".into()},
            endpoint:String::new(),scope:"dot-display-fixture".into(),origin_port:None,extension:None,
            browser_id:None,bezbrowser_namespace:None,bezbrowser_legacy_namespace:None,bezbrowser:None,
            home:"/dot-display-fixture".into(),cwd:"/dot-display-fixture".into(),
        };
        let dot=format!("dot_{}_{}", "a".repeat(64), "b".repeat(32));
        let displayed=|config:&Config| {
            let mut row=json!({"status":"idle","meta":{}});
            decorate(config,&dot,&mut row);
            assert_eq!(row["status"],"idle");
            row["meta"]["dotDisplayActivity"].clone()
        };
        let observe_now = |activity| DisplayLook::begin(&config,&dot).finish(activity);
        observe_now(BrowserActivity::Busy);
        assert_eq!(displayed(&config),"running");
        let mut other=config.clone();other.scope="foreign".into();
        assert_eq!(displayed(&other),"unknown");
        observe_now(BrowserActivity::Idle);
        assert_eq!(displayed(&config),"idle");
        let send=display_send(&config,&dot).unwrap();
        observe_now(BrowserActivity::Idle);
        assert_eq!(displayed(&config),"unknown");
        drop(send);
        assert_eq!(displayed(&config),"unknown");
        let before_send=DisplayLook::begin(&config,&dot);
        drop(display_send(&config,&dot).unwrap());
        before_send.finish(BrowserActivity::Idle);
        assert_eq!(displayed(&config),"unknown");
        let during_send=display_send(&config,&dot).unwrap();
        let while_pending=DisplayLook::begin(&config,&dot);
        drop(during_send);
        observe_now(BrowserActivity::Busy);
        while_pending.finish(BrowserActivity::Idle);
        assert_eq!(displayed(&config),"running");
        observe_now(BrowserActivity::Busy);
        observe_now(BrowserActivity::Unknown);
        assert_eq!(displayed(&config),"unknown");
    }

    #[test]
    fn table_which_dots_are_looked_at() {
        let dot = format!("dot_{}_{}", "a".repeat(64), "b".repeat(32));
        let chats = Chats::from([(dot.clone(), Seen::default()), ("chat".to_owned(), Seen::default()), (format!("dottask_{}", "c".repeat(32)), Seen::default())]);
        for (name, next, expected) in [
            ("never looked at", None, vec![dot.clone()]),
            ("not yet", Some(11), vec![]),
            ("due", Some(10), vec![dot.clone()]),
        ] {
            let next = next.map(|at| (dot.clone(), at)).into_iter().collect();
            assert_eq!(due(&chats, &next, 10), expected, "{name}");
        }
    }

    #[test]
    fn table_when_a_dot_is_looked_at_next() {
        for (name, found, expected) in [
            ("tasks listed", Ok(3), 10 + LOOK_AGAIN_MS),
            ("no tasks", Ok(0), 10 + LOOK_AGAIN_MS),
            ("busy tab", Err(BUSY), 10 + LOOK_RETRY_MS),
            ("failed page", Err("page_failed"), 10 + LOOK_AGAIN_MS),
        ] {
            assert_eq!(next_look(found, 10), expected, "{name}");
        }
    }
}
