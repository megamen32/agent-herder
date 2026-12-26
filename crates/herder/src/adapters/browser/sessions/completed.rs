use super::super::{tab_memory::TabMemory, tab_open};
use super::*;
pub(in crate::adapters::browser) mod evict;
mod observation;
mod open_wait;
mod policy;
mod read_tab;

fn final_answer(rows: &Value) -> Option<&str> {
    let row = rows.as_array()?.last()?;
    let meta = &row["_herder_index"];
    let answer = row["id"].as_str()?;
    (row["role"] == "assistant"
        && valid_route(answer)
        && meta["completionStatus"] == "finished_successfully"
        && meta["endTurn"] == true
        && (meta["phase"].is_null() || meta["phase"] == "final"))
        .then_some(answer)
}

pub(super) fn invalidate(config: &Config, remote: &str) -> Result<(), RpcError> {
    if config.provider == Provider::ChatGpt && config.bezbrowser.is_some() {
        tab_open::memory(config)?
            .remember_tab(&format!("idle:{remote}:"), 0)
            .map_err(stored_error)?;
    }
    Ok(())
}

/// Herder already read the final answer of this conversation.
pub(super) fn finished(config: &Config, remote: &str) -> bool {
    tab_open::memory(config)
        .and_then(|memory| memory.snapshot().map_err(stored_error))
        .is_ok_and(|entries| {
            entries.keys().any(|key| {
                key.starts_with(&format!("idle:{remote}:"))
                    && key.rsplit_once(':').is_some_and(|(_, answer)| valid_route(answer))
            })
        })
}

impl Sessions {
    // Do not request a second lease for a conversation held by this runner.
    pub(in crate::adapters::browser) fn watchdog_reader(&mut self, config: &Config, remote: &str) -> Result<Option<&mut crate::adapters::chatgpt::ChatGptReader>, RpcError> {
        let Some(target) = self.saved_target(config, remote)? else {return Ok(None)};
        if let Some((route, Page::ChatGpt(reader))) = self.writer.as_mut()
            && route == remote && reader.identity().target_id == target {
            return Ok(Some(reader));
        }
        if let Page::ChatGpt(reader) = &mut self.anchor && reader.identity().target_id == target {
            return Ok(Some(reader));
        }
        Ok(None)
    }

    /// Cache `page` as the writer, unless its conversation is already finished:
    /// a finished conversation keeps no page, so its lease cannot outlive the session.
    pub(super) async fn cache_writer(&mut self, config: &Config, id: &str, page: Page) {
        if finished(config, id) {
            page.release().await;
        } else {
            self.release_writer().await;
            self.writer = Some((id.to_owned(), page));
        }
    }

    /// A finished conversation must not keep its tab leased through the cached
    /// writer: later reads attach, read and release instead of renewing it.
    pub(in crate::adapters::browser) async fn release_finished_writer(&mut self, config: &Config) {
        if self.writer.as_ref().is_some_and(|(route, _)| finished(config, route)) {
            self.release_writer().await;
        }
    }

    /// The tab kept for the running turn of this chat may be closed by hand: it is let go, and the chat is read elsewhere.
    async fn drop_closed_writer(&mut self, remote: &str) {
        if let Some((route, page)) = self.writer.as_mut()
            && route == remote
            && matches!(page.connection().location().await, Err(crate::adapters::cdp::CdpError::TabNotFound))
        {
            self.release_writer().await;
        }
    }

    // At capacity our own reader lease can hide the only eligible completed tab.
    pub(super) async fn yield_completed_reader(&mut self, config: &Config) -> bool {
        if !matches!(self.anchor_slot, anchor::Slot::Reader) {
            return false;
        }
        let Ok(entries) = tab_open::memory(config).and_then(|m| m.snapshot().map_err(stored_error))
        else {
            return false;
        };
        let Ok(drafts) = self.drafts.list() else {
            return false;
        };
        let Some((tab, remote)) = policy::replacement(&entries, &drafts, self.anchor.target())
        else {
            return false;
        };
        let Ok(mut next) = Page::attach(config, &format!("bezbrowser-tab-{tab}")).await else {
            return false;
        };
        if next.on_route(config.provider, remote).await != Ok(true) {
            next.release().await;
            return false;
        }
        std::mem::replace(&mut self.anchor, next).release().await;
        true
    }

    pub(in crate::adapters::browser) async fn mounted_reader(config: &Config, id: &str) -> Result<Option<Self>, RpcError> {
        let remote = match Self::cached_route(config, id) {
            Ok(remote) => remote,
            Err(RpcError::Missing) => return Ok(None),
            Err(error) => return Err(error),
        };
        let Some(mut page) = mounted_page(config, &remote).await? else { return Ok(None) };
        page.connection().mark_reusable();
        Self::with_anchor(config, page).map(Some)
    }

    /// The rows of the chat; when the read is refused by our own pause or fails, the whole answer the page's stream
    /// already carried (no page read, no pause), if there is one.
    pub(super) async fn messages_for_remote(
        &mut self,
        config: &Config,
        remote: &str,
        session: &str,
        limit: usize,
    ) -> Result<Value, RpcError> {
        let read = self.read_messages_for_remote(config, (remote, remote), session, limit).await;
        if !matches!(read, Err(RpcError::RateLimited(_) | RpcError::Paused(..) | RpcError::Unavailable)) || config.provider != Provider::ChatGpt {
            return read;
        }
        super::super::stream_rows::or_stream(read, super::super::stream_rows::of(config, remote, session, limit).await)
    }

    /// The chat is not read on the anchor but through its own tab (see `own_tab`).
    fn shown_elsewhere(&self, config: &Config, remote: &str) -> Result<bool, RpcError> {
        let target = self.saved_target(config, remote).map_err(|e| { crate::adapters::chatgpt::diag_emit(&format!("chatgpt read step=saved_target error={e:?}")); e })?;
        Ok(super::read_step::own_tab(target.as_deref(), self.anchor.target(), config.provider == Provider::ChatGpt && config.bezbrowser.is_some()))
    }

    /// `place`: what is read on the tab of `remote`, the chat itself or a task of the Dot.
    pub(super) async fn read_messages_for_remote(
        &mut self,
        config: &Config,
        (remote, place): (&str, &str),
        session: &str,
        limit: usize,
    ) -> Result<Value, RpcError> {
        self.take_up(config, remote).await;
        self.drop_closed_writer(remote).await;
        let writing = writer_owns_route(self.writer.as_ref().map(|(route, _)| route.as_str()), remote);
        let rows = if writing {
            self.writer
                .as_mut()
                .ok_or(RpcError::Unavailable)?
                .1
                .messages(place, session, limit)
                .await?
        } else if self.shown_elsewhere(config, remote)?
            // Chrome can restore the same conversation under a new tab id.
            && !self.anchor.on_route(config.provider, remote).await.unwrap_or(false) // a vanished anchor shows nothing: the chat is read through its own tab
        {
            // The page cache belongs to the mounted conversation, not the owner's anchor.
            match mounted_page(config, remote).await.map_err(|e| { crate::adapters::chatgpt::diag_emit(&format!("chatgpt read step=mounted_page error={e:?}")); e })? {
                Some(mut page) => {
                    let result = page.messages(place, session, limit).await;
                    page.release().await;
                    result?
                }
                None => read_in_opened_tab(config, remote, place, session, limit).await.map_err(|e| { crate::adapters::chatgpt::diag_emit(&format!("chatgpt read step=opened_tab error={e:?}")); e })?,
            }
        } else {
            self.anchor.messages(place, session, limit).await.map_err(|e| super::read_step::anchor_failed(e))?
        };
        if config.provider == Provider::ChatGpt
            && config.bezbrowser.is_some()
            && let Some(answer) = final_answer(&rows)
            && let Ok(Some(target)) = self.saved_target(config, remote)
            && let Ok(memory) = tab_open::memory(config)
        {
            let now = chrono::Utc::now().timestamp_millis() as u64;
            let _ = memory.remember_tab(&format!("idle:{remote}:{answer}"), now);
            match policy::release(
                writing,
                self.anchor.target() == target,
                matches!(self.anchor_slot, anchor::Slot::Reader),
                memory.remembered_tab("anchor").ok().flatten().is_some(),
            ) {
                policy::Release::Writer => {
                    self.release_writer().await;
                    self.drain_completed_hint().await;
                }
                policy::Release::Swap => {
                    if let Ok(home) = tab_open::existing_anchor(config).await {
                        let old = std::mem::replace(&mut self.anchor, home);
                        old.release().await;
                    }
                }
                policy::Release::Keep => (),
            }
        }
        Ok(rows)
    }
}

pub(in crate::adapters::browser) async fn mounted_page(config: &Config, remote: &str) -> Result<Option<Page>, RpcError> {
    use crate::adapters::chatgpt::passive::{observe_cached, PassiveError};
    // The tab of a running turn is not claimed by a read: each claim is a new lease and loses the page script's events.
    if let (Some(browser), Some(mcp)) = (config.browser_id.as_deref(), config.bezbrowser.clone())
        && super::super::page::turn_protected(mcp, browser, remote).await
    {
        crate::adapters::chatgpt::diag_emit("chatgpt read refused: the tab of a running turn is not claimed by a read");
        return Err(RpcError::Unavailable);
    }
    observe_cached(
        config.bezbrowser.clone().ok_or(RpcError::Unavailable)?,
        config.identity.clone(),
        config.browser_id.as_deref().ok_or(RpcError::Unavailable)?,
        remote,
        &config.scope,
    ).await.map(|page| page.map(|reader| Page::ChatGpt(reader.into_reader())))
        .map_err(|error| match error {
            PassiveError::Transport | PassiveError::NoData | PassiveError::RateLimited(_) => {
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt read refused: the passive read of the mounted tab failed ({})", match error { PassiveError::Transport => "transport", PassiveError::NoData => "no data on the page", _ => "rate limited" }));
                RpcError::Unavailable
            }
            PassiveError::AccountChanged | PassiveError::Duplicate => RpcError::Identity,
        })
}

/// A bound conversation with no mounted tab is read from a short-lived tab of
/// its own: open `/c/<id>`, read, close. Making room (evicting herder's oldest
/// finished tab) is the same fail-open path a create uses.
/// How long the page gets to load the chat by itself before the read: polls of the page cache, no request.
const WARM_POLLS: usize = 20;
const WARM_POLL: std::time::Duration = std::time::Duration::from_millis(400);

async fn read_in_opened_tab(config: &Config, remote: &str, place: &str, session: &str, limit: usize) -> Result<Value, RpcError> {
    let (chat, session) = (place.to_owned(), session.to_owned());
    with_opened_tab(config, remote, "messages", move |page: &mut Page| {
        Box::pin(async move {
            let rows = page.messages(&chat, &session, limit).await;
            if rows.is_err() && let Page::ChatGpt(reader) = &mut *page {
                // The RPC error hides the cause; look at the page cache once more (no request) for the diag line.
                let cause = reader.snapshot_mode(&chat, true, true).await.err();
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt read-open cause={:?}", cause.map(|e| format!("{e:?}").chars().take(160).collect::<String>())));
            }
            rows
        })
    })
    .await
}

/// A tab of this profile that shows `remote`, attached when it is free and still on the chat. Tabs without our route
/// label (read tabs, writers let go, tabs opened by hand) are not what the conversation resolver chooses; opening
/// another tab for each send left two tabs on one role chat and nine on one Dot (live pro100, 26.12.2026).
pub(super) async fn attach_showing(config: &Config, remote: &str) -> Option<Page> {
    let listing = tab_open::list_tabs(config).await.ok()?;
    for tab in super::text_binding::tabs_on(&listing, config.browser_id.as_deref(), remote).into_iter().take(ATTACH_TRIES) {
        let Ok(mut page) = Page::attach(config, &format!("bezbrowser-tab-{tab}")).await else { continue };
        if matches!(page.on_route(config.provider, remote).await, Ok(true)) {
            return Some(page);
        }
        page.release().await;
    }
    None
}

/// How many tabs on one chat a send asks for before it opens its own.
const ATTACH_TRIES: usize = 3;

/// A new tab of ours on `remote`, for a request that has to write to a chat nobody has open. Marked as a
/// read-only tab so that eviction may close it once the chat is finished and untouched.
pub(super) async fn open_chat_tab(config: &Config, remote: &str) -> Result<Page, RpcError> {
    // The tab is created on the chat itself (one load of the site, the network script in front of it).
    let landing = format!("{}{}", config.provider.origin(), crate::adapters::chatgpt::dots::path(remote));
    let mut page = super::super::page::LANDING.scope(landing, tab_open::open(config, super::super::tab_choice::Intent::Fresh)).await?;
    // The page script refuses to leave a home page that has no composer yet: wait for it, and once more after a refusal.
    let opened = async {
        if !page.on_route(config.provider, remote).await.unwrap_or(false) {
            open_waiting(&mut page, remote).await?;
        }
        if page.on_route(config.provider, remote).await? { Ok(()) } else { Err(RpcError::Identity) }
    }
    .await;
    if let Err(error) = opened {
        page.close_created().await;
        return Err(error);
    }
    if let Some(id) = page.target().strip_prefix("bezbrowser-tab-").and_then(|n| n.parse::<u64>().ok())
        && let Ok(memory) = tab_open::memory(config) {
        let _ = memory.remember_tab(&format!("readtab:{id}"), id);
    }
    Ok(page)
}

/// Open `remote` in a tab that was just created: wait until the tab is a home page with a composer, and once more
/// after a refusal (the page script refuses to leave a home that is not ready: `open_not_home`, `open_no_editor`).
async fn open_waiting(page: &mut Page, remote: &str) -> Result<(), RpcError> {
    if wait_for_composer(page).await {
        let first = page.open_conversation(remote).await;
        if first.is_ok() {
            return first;
        }
        if let Page::ChatGpt(reader) = &mut *page {
            reader.rearm_blank();
            if wait_for_composer(page).await {
                return page.open_conversation(remote).await;
            }
        }
    }
    // The tab never became a home page with a composer (an account that resumes its last Dot lands on `/dots/…`):
    // the page script has nothing to start from, so the chat is opened by navigating the tab itself.
    match page {
        Page::ChatGpt(reader) => {
            reader.mark_navigated();
            reader.reopen_conversation(remote).await.map_err(Into::into)
        }
        _ => Err(RpcError::Unavailable),
    }
}

/// Poll the new tab until it is a home page with a composer (best effort: the caller goes on after the allowance).
async fn wait_for_composer(page: &mut Page) -> bool {
    let started = std::time::Instant::now();
    let mut last = String::from("no answer");
    let mut on_a_dot_since: Option<std::time::Instant> = None;
    loop {
        match page.connection().evaluate(open_wait::PROBE).await {
            Ok(answer) if open_wait::ready(&answer) => return true,
            Ok(answer) => {
                last = open_wait::describe(&answer);
                on_a_dot_since = if open_wait::landed_on_a_dot(&answer) { on_a_dot_since.or_else(|| Some(std::time::Instant::now())) } else { None };
            }
            Err(error) => last = format!("error {error:?}"),
        }
        if on_a_dot_since.is_some_and(|since| since.elapsed() >= open_wait::DOT_GRACE) {
            crate::adapters::chatgpt::diag_emit(&format!("chatgpt open-wait gave_up_on_dot last={last}"));
            return false;
        }
        match open_wait::pause(started.elapsed()) {
            Some(pause) => tokio::time::sleep(pause).await,
            None => {
                // The wait gave up: say what the page looked like.
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt open-wait gave_up last={last}"));
                return false;
            }
        }
    }
}

/// The newest tab of this profile that shows the chat, if any.
pub(super) async fn tab_showing(config: &Config, remote: &str) -> Option<u64> {
    let listing = tab_open::list_tabs(config).await.ok()?;
    super::text_binding::chat_tabs(&listing, config.browser_id.as_deref()).into_iter().find(|(_, route)| route == remote).map(|(tab, _)| tab)
}

/// Open (or reuse) a reading tab on `remote`, let the page load the chat itself, run `op` on it and
/// keep the tab for the next read when `op` worked. `stage` names `op` in the diag lines.
pub(super) async fn with_opened_tab<T: Send + 'static>(
    config: &Config,
    remote: &str,
    stage: &'static str,
    op: impl for<'a> FnOnce(&'a mut Page) -> super::bounded_read::Step<'a, Result<T, RpcError>> + Send + 'static,
) -> Result<T, RpcError> {
    if config.provider != Provider::ChatGpt || config.bezbrowser.is_none() {
        return Err(RpcError::Missing);
    }
    use super::bounded_read::stage_line;
    use crate::adapters::chatgpt::{cooldown_remaining, diag_emit};
    // After a 429 the profile reads nothing for minutes and a fresh tab has no cache: do not open one.
    if let Some(left) = config.browser_id.as_deref().and_then(cooldown_remaining) {
        return Err(RpcError::RateLimited(Some(left.saturating_mul(1000))));
    }
    // Every such read is a request of ours: spread them over the profile and over the chats. Our own spacing names itself.
    let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
    super::read_gap::book(config.browser_id.as_deref().unwrap_or_default(), remote, now).map_err(|wait| RpcError::Paused("local_read_pause", wait))?;
    diag_emit(&super::read_gap::asked_line(remote));
    let remote = remote.to_owned();
    let (chat, shown) = (remote.clone(), remote.clone());
    // Where a tab created for this read enters (the chat itself), and the provider, for the closure that outlives `config`.
    let landing = format!("{}{}", config.provider.origin(), crate::adapters::chatgpt::dots::path(&remote));
    let provider = config.provider;
    let started = std::time::Instant::now();
    let owner = config.browser_id.clone();
    let profile = owner.clone().unwrap_or_default();
    let read_fine = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = read_fine.clone();
    let reused = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reused_flag = reused.clone();
    use std::sync::atomic::Ordering;
    let result = super::bounded_read::within(
        super::bounded_read::BUDGET,
        async {
            let mut kept = config.browser_id.as_deref().and_then(read_tab::take);
            // The tab kept from the last read may be gone (a closed window): it is let go, and the read opens its own.
            if let Some(page) = kept.as_mut() && matches!(page.connection().location().await, Err(crate::adapters::cdp::CdpError::TabNotFound)) {
                if let Some(page) = kept.take() { page.close_created().await; }
            }
            reused_flag.store(kept.is_some(), Ordering::SeqCst);
            let page = match kept {
                Some(page) => Ok(page),
                // Created on the chat itself: one load of the site, the network script in front of it.
                None => super::super::page::LANDING.scope(landing.clone(), tab_open::open(config, super::super::tab_choice::Intent::Fresh)).await,
            };
            // Remember the tab as one opened only to read: after a restart it is an orphan eviction may close.
            if let Ok(page) = &page && let Some(id) = page.target().strip_prefix("bezbrowser-tab-").and_then(|n| n.parse::<u64>().ok())
                && let Ok(memory) = tab_open::memory(config) {
                let _ = memory.remember_tab(&format!("readtab:{id}"), id);
            }
            diag_emit(&stage_line("open", started, page.as_ref().map(|_| ())));
            page
        },
        move |page: &mut Page| {
            Box::pin(async move {
                // A tab created on the chat needs no second navigation.
                let landed = !reused.load(Ordering::SeqCst) && page.on_route(provider, &remote).await.unwrap_or(false);
                let opened = if landed {
                    Ok(())
                } else {
                    match &mut *page {
                        Page::ChatGpt(reader) if reused.load(Ordering::SeqCst) => { reader.mark_navigated(); reader.reopen_conversation(&remote).await.map_err(Into::into) } // a kept tab is no blank home, whatever it was opened as
                        _ => open_waiting(page, &remote).await,
                    }
                };
                diag_emit(&stage_line("navigate", started, opened.as_ref().map(|_| ())));
                opened?;
                // The page loads the chat itself right after the navigation. Read what it loaded, not
                // earlier: a read before that finds no cache and fetches on its own, which is how the
                // profile got its 429 cooldowns.
                if let Page::ChatGpt(reader) = &mut *page && !crate::adapters::chatgpt::dots::is_session(&remote) { // a Dot has no such cache
                    let mut loaded = false;
                    for _ in 0..WARM_POLLS {
                        loaded = reader.snapshot_mode(&remote, true, true).await.is_ok();
                        if loaded { break; }
                        tokio::time::sleep(WARM_POLL).await;
                    }
                    if !loaded { super::read_gap::note_page_limit(page, &profile, now).await; }
                }
                let out = op(page).await;
                diag_emit(&stage_line(stage, started, out.as_ref().map(|_| ())));
                flag.store(out.is_ok(), Ordering::SeqCst);
                out
            })
        },
        move |page| Box::pin(async move {
            // A tab that read fine stays for the next read; a failed one is closed.
            match (read_fine.load(Ordering::SeqCst), owner) {
                (true, Some(owner)) => read_tab::keep(&owner, &shown, page).await,
                _ => page.close_created().await,
            }
        }),
    )
    .await;
    diag_emit(&stage_line("done", started, result.as_ref().map(|_| ())));
    // A chat that keeps failing is asked less and less often (a rate limit says nothing about the chat).
    super::read_gap::settle(config.browser_id.as_deref().unwrap_or_default(), &chat, result.is_ok() || matches!(result, Err(RpcError::RateLimited(_))));
    result
}

// Only an explicit send may restore an evicted chat; a read opens a short-lived tab only for a bound conversation.
pub(super) async fn reopen(
    config: &Config,
    store: &DraftStore,
    remote: &str,
) -> Result<Option<Page>, RpcError> {
    let memory = tab_open::memory(config)?;
    let eviction = format!("evicted:{remote}");
    let Some(tab) = memory.remembered_tab(&eviction).map_err(stored_error)? else {
        return Ok(None);
    };
    let previous = format!("bezbrowser-tab-{tab}");
    // A timed-out close may have left a leased tab alive. Do not open a second writer.
    let listing = super::super::page::call_mcp(
        config.bezbrowser.clone().ok_or(RpcError::Unavailable)?,
        "browser_tabs",
        json!({"action":"list","browserId":config.browser_id}),
    )
    .await
    .map_err(|_| RpcError::Unavailable)?;
    match policy::reopen_verdict(&listing, config.browser_id.as_deref(), tab, remote) {
        policy::Reopen::Open => (),
        policy::Reopen::Unknown => return Err(RpcError::Unavailable),
        // A tab that can write is open (the chat shown by one, or the evicted id on another page): the old record only
        // said that a tab of this chat was closed once, and kept every later send out of the open tab.
        policy::Reopen::TakeOpen => {
            let _ = memory.forget_tab(&eviction);
            return Ok(None);
        }
    }
    let drafts = store.list().map_err(stored_error)?;
    let Some(draft) = policy::binding(&drafts, remote, tab, None) else {
        return Ok(None);
    };
    let mut page = tab_open::open(config, super::super::tab_choice::Intent::Fresh).await?;
    let result = async {
        let target = page
            .target()
            .strip_prefix("bezbrowser-tab-")
            .and_then(|s| s.parse().ok())
            .ok_or(RpcError::Identity)?;
        page.open_conversation(remote).await?;
        if !page.on_route(config.provider, remote).await? {
            return Err(RpcError::Identity);
        }
        let mark = format!(
            "(()=>{{sessionStorage.setItem('herder.reserved',{});return true}})()",
            json!(draft.id)
        );
        if !page
            .connection()
            .evaluate(&mark)
            .await
            .is_ok_and(|v| v == true)
        {
            return Err(RpcError::Unavailable);
        }
        Ok(target)
    }
    .await;
    let target = match result {
        Ok(target) => target,
        Err(error) => {
            page.close_created().await;
            return Err(error);
        }
    };
    if let Err(error) = store.retarget(&draft.id, &previous, page.target()) {
        // rename may already be visible when the directory sync fails.
        let observed = store.get(&draft.id).ok().and_then(|d| d.target_id);
        match policy::publication(observed.as_deref(), page.target()) {
            policy::Publication::Published => (),
            policy::Publication::Elsewhere => {
                page.close_created().await;
                return Err(stored_error(error));
            }
            policy::Publication::Unknown => {
                page.release().await;
                return Err(stored_error(error));
            }
        }
    }
    if memory.remember_tab(&draft.id, target).is_ok() {
        let _ = memory.forget_tab(&eviction);
    }
    Ok(Some(page))
}

impl Sessions {
    pub(super) async fn drain_completed_hint(&mut self) {
        if let Some(hint) = self.answer_ready.as_mut()
            && !hint.retired.is_empty()
            && let Some(active) = hint.active.as_mut()
        {
            let _ = timeout_at(Instant::now() + CLEANUP_BUDGET, active.settle()).await;
            self.consume_hint(false).await;
        }
        let _ = self
            .wait_retired_releases(Instant::now() + CLEANUP_BUDGET)
            .await;
    }
}

#[test]
fn only_final_read_answers_are_reusable() {
    let mut rows = json!([{"role":"assistant","id":"answer","_herder_index":{"phase":"final","completionStatus":"finished_successfully","endTurn":true}}]);
    assert_eq!(final_answer(&rows), Some("answer"));
    for (field, value) in [
        ("phase", json!("commentary")),
        ("endTurn", json!(false)),
        ("completionStatus", json!("in_progress")),
    ] {
        let mut partial = rows.clone();
        partial[0]["_herder_index"][field] = value;
        assert_eq!(final_answer(&partial), None);
    }
    rows.as_array_mut()
        .unwrap()
        .push(json!({"role":"user","id":"next"}));
    assert_eq!(final_answer(&rows), None);
}


/// Polls of the runner every 2 s while a turn runs must not claim the tab the turn keeps (every claim is a new lease):
/// the read of the mounted page answers `Unavailable` at once, with no call to the browser.
#[tokio::test]
async fn polls_during_a_held_turn_make_no_claim_of_its_tab() {
    use crate::adapters::cdp::CdpTargetIdentity;
    use std::sync::{Arc, Mutex};
    struct Counting(Mutex<Vec<String>>);
    impl crate::application::browser_chat_parent::BrowserMcp for Counting {
        fn call(&self, tool: &str, _: Value) -> Result<Value, crate::application::completion::ParentSinkError> {
            self.0.lock().unwrap().push(tool.to_owned());
            // The page's script says the turn of the chat runs, since just now.
            let now = chrono::Utc::now().timestamp_millis();
            Ok(match tool {
                "browser_script_events" => json!({"events": [{"name": "conversation", "ts": now, "data": {"conversationId": "6b26ccc5-cc68-83ed-8328-7ccfd1d063c0", "startedAt": 10}}], "next": 1}),
                _ => Value::Null,
            })
        }
    }
    let chat = "6b26ccc5-cc68-83ed-8328-7ccfd1d063c0";
    let calls = Arc::new(Counting(Mutex::new(vec![])));
    let home = tempfile::tempdir().unwrap();
    let browser = "browser-hold-polls";
    let config = Config { provider: Provider::ChatGpt, identity: CdpTargetIdentity { node_id: "node".into(), instance_id: "instance".into(), browser_context_id: "profile".into(), target_id: "bezbrowser-anchor".into() }, endpoint: "https://chatgpt.com".into(), scope: "a".repeat(64), origin_port: None, extension: None, browser_id: Some(browser.into()), bezbrowser_namespace: Some("binding".into()), bezbrowser_legacy_namespace: None, bezbrowser: Some(calls.clone()), home: home.path().into(), cwd: home.path().into() };
    super::super::page::hold_for_test(browser, 5, chat);
    for _ in 0..5 {
        assert_eq!(mounted_page(&config, chat).await.err(), Some(RpcError::Unavailable));
    }
    assert!(!calls.0.lock().unwrap().iter().any(|tool| tool != "browser_script_events"), "{:?}", calls.0.lock().unwrap());
    super::super::page::release_for_test(browser, 5);
}
