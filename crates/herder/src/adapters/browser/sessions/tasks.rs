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

pub(in crate::adapters::browser) fn child_roots(config: &Config, dot: &str) -> Vec<String> {
    if config.provider != Provider::ChatGpt || !dots::is_session(dot) { return Vec::new(); }
    seen_chats::known(config).into_iter().filter_map(|(id, seen)| {
        let task = seen.task?;
        (task.dot == dot && dot_tasks::reply_id(&task.topic)? == id).then_some(task.topic)
    }).collect()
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

type AccountKey = (std::path::PathBuf, String, String, String, String);
type Schedule = HashMap<AccountKey, AccountSchedule>;

#[derive(Default)]
struct AccountSchedule {
    running: bool,
    next: HashMap<String, u64>,
}

impl AccountSchedule {
    /// Pure: at most one sweep uses this account's browser, even if a batch outlasts the retry interval.
    fn book(&mut self, chats: &Chats, now: u64) -> Vec<String> {
        if self.running {
            return Vec::new();
        }
        let due: Vec<_> = chats.keys().filter(|id| {
            dots::is_session(id) && self.next.get(*id).is_none_or(|at| *at <= now)
        }).cloned().collect();
        self.running = !due.is_empty();
        due
    }
}

/// Pure: when a Dot whose look ended at \`now\` with \`found\` is looked at next. Only a busy tab is worth a soon retry: a page that
/// failed would be opened, and ask the site, over and over.
fn next_look(found: Result<usize, &str>, now: u64) -> u64 {
    now + if found == Err(BUSY) { LOOK_RETRY_MS } else { LOOK_AGAIN_MS }
}

static NEXT: std::sync::LazyLock<Mutex<Schedule>> = std::sync::LazyLock::new(Default::default);

fn now_ms() -> u64 {
    chrono::Utc::now().timestamp_millis().max(0) as u64
}

// The existing task look supplies display evidence independently of native
// activity, which is still used for send/stop/recovery decisions.
type DisplayKey = (AccountKey, String);
static DISPLAY: std::sync::LazyLock<Mutex<HashMap<DisplayKey, (u64, BrowserActivity)>>> = std::sync::LazyLock::new(Default::default);

fn account_key(config: &Config) -> AccountKey {
    (config.home.clone(), config.scope.clone(), config.identity.node_id.clone(), config.identity.instance_id.clone(),
        config.identity.browser_context_id.clone())
}

fn display_key(config: &Config, dot: &str) -> DisplayKey {
    (account_key(config), dot.to_owned())
}

fn observe_display(config: &Config, dot: &str, at: u64, activity: BrowserActivity) {
    let now = now_ms();
    let mut cache = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
    cache.retain(|_, (at, _)| now.checked_sub(*at).is_some_and(|age| age < LOOK_AGAIN_MS));
    let key = display_key(config, dot);
    if activity == BrowserActivity::Unknown {
        cache.remove(&key);
    } else if now.checked_sub(at).is_some_and(|age| age < LOOK_AGAIN_MS)
        && cache.get(&key).is_none_or(|(old, _)| *old <= at) {
        cache.insert(key, (at, activity));
    }
}

pub(super) fn decorate(config: &Config, dot: &str, row: &mut Value) {
    if config.provider != Provider::ChatGpt || !dots::is_session(dot) { return; }
    let key = display_key(config, dot);
    let cache = DISPLAY.lock().unwrap_or_else(|e| e.into_inner());
    let observation = cache.get(&key).filter(|(at, _)| now_ms().checked_sub(*at).is_some_and(|age| age < LOOK_AGAIN_MS));
    row["meta"]["dotDisplayActivity"] = json!(match observation.map_or(BrowserActivity::Unknown, |(_, activity)| *activity) {
        BrowserActivity::Busy => "running", BrowserActivity::Idle => "idle", BrowserActivity::Unknown => "unknown",
    });
    if let Some((at, _)) = observation {
        row["meta"]["dotDisplayObservedAtMs"] = json!(at);
    }
}

// Release even if the worker is cancelled. Only Dots actually visited get a new deadline.
struct SweepGuard(AccountKey);

impl Drop for SweepGuard {
    fn drop(&mut self) {
        if let Some(schedule) = NEXT.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&self.0) {
            schedule.running = false;
        }
    }
}

/// Look at the due Dots behind the answer of a listing. One sweep at a time per account, in existing
/// Dot tabs or the shared reading tab.
pub(super) fn look_behind(config: &Config, chats: &Chats) {
    if config.provider != Provider::ChatGpt || config.bezbrowser.is_none() {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
    let account = account_key(config);
    let dots = NEXT.lock().unwrap_or_else(|e| e.into_inner()).entry(account.clone())
        .or_default().book(chats, now_ms());
    if dots.is_empty() {
        return;
    }
    let config = config.clone();
    let sweep = SweepGuard(account);
    runtime.spawn(async move {
        // Keep the entire guard alive, including when a task is dropped before its first poll.
        let sweep = sweep;
        for dot in dots {
            let found = look(&config, &dot).await;
            if found.is_err() { observe_display(&config, &dot, now_ms(), BrowserActivity::Unknown); }
            crate::adapters::chatgpt::diag_emit(&format!("chatgpt dot tasks looked at: {}", found.map_or_else(|why| format!("no ({why})"), |count| count.to_string())));
            NEXT.lock().unwrap_or_else(|e| e.into_inner()).entry(sweep.0.clone())
                .or_default().next.insert(dot, next_look(found, now_ms()));
        }
    });
}

const BUSY: &str = "tab_busy";

async fn look(config: &Config, dot: &str) -> Result<usize, &'static str> {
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
        Ok((answer, at)) => {
            observe_display(config, dot, at, dot_tasks::display_activity(&answer));
            Ok(seen_chats::take_in_tasks(config, dot, &answer))
        },
        // Another read had the turn.
        Err(RpcError::Paused(..)) => Err(BUSY),
        Err(_) => Err("page_failed"),
    }
}

async fn tasks_on(page: &mut Page, dot: &str) -> Result<(Value, u64), RpcError> {
    match page {
        Page::ChatGpt(reader) => {
            let answer = reader.dot_task_list(dot).await?.ok_or(RpcError::Unavailable)?;
            Ok((answer, now_ms()))
        },
        _ => Err(RpcError::Unsupported),
    }
}

impl Sessions {
    pub(in crate::adapters::browser) async fn create_reply(&mut self, config: &Config, options: &Value, title: &str) -> Result<Value, RpcError> {
        use sha2::{Digest, Sha256};
        use std::io::Write;
        let field = |name: &str| options[name].as_str().filter(|s| !s.trim().is_empty()).ok_or(RpcError::Invalid);
        let (parent, prompt, key) = (field("parent")?, field("prompt")?, field("requestKey")?);
        let SessionId::Remote(dot) = config.provider.parse_id(parent)? else { return Err(RpcError::Invalid) };
        if config.provider != Provider::ChatGpt || config.bezbrowser.is_none() || !dots::is_session(dot) {
            return Ok(json!({"notSubmitted":true,"reason":"Parent must be a Dot room"}));
        }
        let digest = |value: Value| Sha256::digest(value.to_string()).iter().map(|b| format!("{b:02x}")).collect::<String>();
        let dir = super::super::drafts::root_in(&config.home);
        std::fs::create_dir_all(&dir).map_err(|_| RpcError::Unavailable)?;
        let path = dir.join(format!("reply-{}", digest(json!([config.scope,key]))));
        let binding = digest(json!([parent,prompt]));
        // The empty file is a durable in-flight claim. Never post again after a lost receipt.
        let root = match std::fs::File::create_new(&path) {
            Ok(mut file) => {
                file.sync_all().map_err(|_| RpcError::Unavailable)?;
                std::fs::File::open(&dir).and_then(|dir| dir.sync_all()).map_err(|_| RpcError::Unavailable)?;
                let root = self.send(config,parent,key,prompt,&[],None,None).await.map_err(|_| RpcError::Unavailable)?;
                let receipt = json!([binding,root]).to_string();
                file.write_all(receipt.as_bytes()).and_then(|_| file.sync_all()).map_err(|_| RpcError::Unavailable)?;
                root
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                let bytes = std::fs::read(path).map_err(|_| RpcError::Unavailable)?;
                let (saved, root): (String,String) = serde_json::from_slice(&bytes).map_err(|_| RpcError::Unavailable)?;
                if saved != binding { return Err(RpcError::Invalid); }
                root
            }
            Err(_) => return Err(RpcError::Unavailable),
        };
        let remote = dot_tasks::reply_id(&root).ok_or(RpcError::Unavailable)?;
        let id = config.provider.public_route(&remote);
        let seen = Seen {
            title: Some(title.to_owned()), at_ms: Some(chrono::Utc::now().timestamp_millis()),
            task: Some(dot_tasks::Task {dot:dot.to_owned(), topic:root.clone(), ..Default::default()}),
        };
        if !seen_chats::take_in(config, [(remote, seen)]).1 { return Err(RpcError::Unavailable); }
        // Not read here: the site shows a chain a moment after its root, and the root itself is the receipt.
        let mut row = Self::listed_row(config,&id).ok_or(RpcError::Unavailable)?;
        row["nativeInputMessageId"] = json!(root);
        // The caller knows the room by the id it asked with, which may lack the provider's prefix.
        row["parentThreadId"] = json!(parent);
        Ok(row)
    }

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
            Err(error) if dot_tasks::reply_id(&task.topic).is_some() => Err(error),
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
    fn display_observation_is_scoped_timestamped_and_failed_look_clears_it() {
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
        let at=now_ms().saturating_sub(1_000);
        observe_display(&config,&dot,at,BrowserActivity::Busy);
        assert_eq!(displayed(&config),"running");
        let mut row=json!({"status":"idle","meta":{}});
        decorate(&config,&dot,&mut row);
        assert_eq!(row["meta"]["dotDisplayObservedAtMs"],at);
        let mut other=config.clone();other.scope="foreign".into();
        assert_eq!(displayed(&other),"unknown");
        observe_display(&config,&dot,now_ms(),BrowserActivity::Idle);
        assert_eq!(displayed(&config),"idle");
        // A delayed historical observation cannot displace a more recent one.
        observe_display(&config,&dot,at,BrowserActivity::Busy);
        assert_eq!(displayed(&config),"idle");
        observe_display(&config,&dot,now_ms(),BrowserActivity::Unknown);
        assert_eq!(displayed(&config),"unknown");
        observe_display(&config,&dot,now_ms().saturating_sub(LOOK_AGAIN_MS),BrowserActivity::Busy);
        assert_eq!(displayed(&config),"unknown");
    }

    #[test]
    fn booking_dots_deduplicates_an_account_but_does_not_skip_another_account() {
        let dot = format!("dot_{}_{}", "a".repeat(64), "b".repeat(32));
        let chats = Chats::from([(dot.clone(), Seen::default()), ("chat".to_owned(), Seen::default()), (format!("dottask_{}", "c".repeat(32)), Seen::default())]);
        let account = |scope: &str| ("/fixture".into(), scope.to_owned(), "n".into(), "i".into(), "c".into());
        let mut next = Schedule::new();
        assert_eq!(next.entry(account("a")).or_default().book(&chats, 10), [dot.clone()]);
        assert!(next.entry(account("a")).or_default().book(&chats, 10 + LOOK_RETRY_MS).is_empty());
        assert_eq!(next.entry(account("b")).or_default().book(&chats, 10), [dot.clone()]);

        let a = next.get_mut(&account("a")).unwrap();
        let retry = 20 + LOOK_RETRY_MS;
        a.next.insert(dot.clone(), retry);
        a.running = false;
        assert!(a.book(&chats, retry - 1).is_empty());
        assert_eq!(a.book(&chats, retry), [dot]);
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
