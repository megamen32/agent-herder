use super::*;
use super::super::tab_open;

// Chrome keeps sessionStorage per tab. A recycled tab number alone is never ownership.
async fn marker(page: &mut Page, key: &str, write: bool) -> bool {
    let value = json!(key);
    let set = if write { format!("sessionStorage.setItem('herder.reserved',{value});") } else { String::new() };
    let script = format!("(() => {{if (location.href !== 'https://chatgpt.com/') return false; {set} return sessionStorage.getItem('herder.reserved') === {value};}})()");
    page.connection().evaluate(&script).await.is_ok_and(|v| v == true)
}

pub(super) async fn reserve(config: &Config, store: &DraftStore, title: &str, page: &mut Page) -> Result<Draft, RpcError> {
    let id = page.target().strip_prefix("bezbrowser-tab-").and_then(|v| v.parse().ok()).ok_or(RpcError::Identity)?;
    let uuid = super::super::drafts::new_uuid().map_err(stored_error)?;
    let key = format!("draft:{uuid}");
    if !marker(page, &key, true).await { super::super::cause::note("reserve_marker_failed"); return Err(RpcError::Unavailable); }
    tab_open::memory(config)?.remember_tab(&key, id).map_err(stored_error)?;
    store.create_reserved(title, uuid).map_err(stored_error)
}

pub(super) fn invalidate(config: &Config, key: &str) -> Result<(), BrowserSubmitError> {
    tab_open::memory(config).map_err(|_| BrowserSubmitError::Unknown)?
        .forget_tab(key).map_err(|_| BrowserSubmitError::Unknown)
}

pub(super) async fn discard(page: &mut Page) {
    let _ = page.connection().evaluate("sessionStorage.removeItem('herder.reserved')").await;
}

/// Pure: the tab to attach to for a chat bound to `target`: none when the bridge called it gone (see `dead_targets`). The chat
/// stays bound: a read still goes through `read_in_opened_tab`, which needs the binding and not the tab (24.12: filtering the
/// binding itself sent every chat with a dead tab to the anchor, which cannot read it, and none of them was read).
fn attachable(target: Option<String>, is_dead: &dyn Fn(&str) -> bool) -> Option<String> {
    target.filter(|target| !is_dead(target))
}

#[test]
fn a_dead_tab_is_not_attached_to_but_the_binding_of_the_chat_stays() {
    let dead = |target: &str| target == "bezbrowser-tab-1";
    assert_eq!(attachable(Some("bezbrowser-tab-1".into()), &dead), None);
    assert_eq!(attachable(Some("bezbrowser-tab-2".into()), &dead), Some("bezbrowser-tab-2".into()));
    assert_eq!(attachable(None, &dead), None);
}

fn read_binding(draft: Draft) -> (Option<String>, Option<String>) {
    match (draft.state, draft.chatgpt_attempt) {
        (DraftState::Uncertain, Some(attempt)) => (attempt.remote, Some(attempt.target)),
        _ => (draft.remote_id, draft.target_id),
    }
}

fn saved_draft(drafts: &DraftStore, remote: &str) -> Result<Option<Draft>, RpcError> {
    let mut bound = drafts.list().map_err(stored_error)?.into_iter()
        .filter(|d| d.remote_id.as_deref() == Some(remote) && d.state == DraftState::Admitted && d.target_id.is_some());
    let first = bound.next();
    if bound.next().is_some() { return Err(RpcError::Identity); }
    Ok(first)
}

fn saved(drafts: &DraftStore, remote: &str) -> Result<Option<String>, RpcError> {
    Ok(saved_draft(drafts, remote)?.and_then(|draft| draft.target_id))
}

impl Sessions {
    pub(super) fn saved_draft(&self, config: &Config, remote: &str) -> Result<Option<Draft>, RpcError> {
        if config.provider != Provider::ChatGpt || config.bezbrowser.is_none() { return Ok(None); }
        saved_draft(&self.drafts, remote)
    }

    pub(super) fn saved_target(&self, config: &Config, remote: &str) -> Result<Option<String>, RpcError> {
        Ok(self.saved_draft(config, remote)?.and_then(|draft| draft.target_id))
    }

    pub(in crate::adapters::browser) async fn for_request(config: &Config, id: &str, sending: bool) -> Result<Self, RpcError> {
        let drafts = Self::store(config);
        let (remote, target) = match config.provider.parse_id(id)? {
            SessionId::Remote(remote) => (Some(remote.to_owned()), saved(&drafts, remote)?),
            SessionId::Draft(key) => {
                let draft = drafts.get(&key).map_err(stored_error)?;
                if draft.state == DraftState::Pending {
                    let mut sessions = Self::with_anchor(config, restore(config, &key).await?)?;
                    sessions.anchor_slot = anchor::Slot::Reserved(key);
                    return Ok(sessions);
                }
                read_binding(draft)
            }
        };
        if let (Some(remote), Some(target)) = (&remote, attachable(target, &super::super::dead_targets::is_dead))
            && let Ok(mut page) = Page::attach(config, &target).await
        {
            if page.on_route(config.provider, remote).await == Ok(true) {
                page.connection().mark_reusable();
                return Self::with_anchor(config, page);
            }
            page.release().await;
        }
        if let Some(remote) = remote {
            if sending && let Some(page) = super::completed::reopen(config, &drafts, &remote).await? {
                let mut sessions = Self::with_anchor(config, page)?;
                sessions.anchor_slot = anchor::Slot::Reader;
                return Ok(sessions);
            }
            match tab_open::open(config, super::super::tab_choice::Intent::Conversation(&remote)).await {
                Ok(page) => return Self::with_anchor(config, page),
                Err(RpcError::Missing | RpcError::Unavailable) => (),
                Err(error) => return Err(error),
            }
            // No tab of that chat anywhere (closed, evicted without a note, a restart): a send opens the chat
            // in a tab of its own under our lease; it is released when the request is done.
            if sending && config.provider == Provider::ChatGpt && config.bezbrowser.is_some() {
                let page = match super::completed::attach_showing(config, &remote).await {
                    Some(page) => page,
                    None => super::completed::open_chat_tab(config, &remote).await?,
                };
                let mut sessions = Self::with_anchor(config, page)?;
                sessions.anchor_slot = anchor::Slot::Reader;
                return Ok(sessions);
            }
        }
        // A home tab cannot prove ownership of the requested conversation.
        if sending { return Err(RpcError::Unavailable); }
        match Self::open_read_only(config).await {
            // Every tab of the runner is gone (closed by hand, a lost window): a read opens the anchor itself instead of
            // refusing every chat until a write comes (fail open; the tab ceiling still applies to the new tab). A slow
            // anchor is not tried again at once and is not waited for longer than a few seconds: the runner is serial.
            Err(RpcError::Unavailable | RpcError::Missing) => {
                let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
                if let Some(left) = super::anchor_pause::left(now) {
                    crate::adapters::chatgpt::diag_emit(&format!("chatgpt read found no anchor tab: not opening one for {} s more", left / 1000));
                    super::super::cause::note("anchor_open_paused");
                    return Err(RpcError::Unavailable);
                }
                crate::adapters::chatgpt::diag_emit("chatgpt read found no anchor tab: opening one");
                // Not cut short: a page that needs 30 s to load still ends in an anchor (a try that is dropped leaves its tab behind).
                let opened = Self::open(config).await;
                let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
                match opened {
                    Ok(sessions) => { super::anchor_pause::settle(true, now); Ok(sessions) }
                    Err(error) => {
                        super::anchor_pause::settle(false, now);
                        crate::adapters::chatgpt::diag_emit(&format!("chatgpt anchor open for a read failed: {error:?} cause={:?}", crate::adapters::browser::cause::current()));
                        Err(error)
                    }
                }
            }
            other => other,
        }
    }

    pub(super) async fn restore_if_needed(&mut self, config: &Config, key: &str) -> Result<(), RpcError> {
        if config.provider != Provider::ChatGpt || config.bezbrowser.is_none()
            || self.anchor_slot.matches(key) || self.reserved.contains_key(key) { return Ok(()); }
        let target = remembered(config, key)?;
        if target == self.anchor.target() {
            resume(&mut self.anchor, key).await?;
            self.anchor_slot = anchor::Slot::Reserved(key.to_owned());
        } else {
            self.reserved.insert(key.to_owned(), restore(config, key).await?);
        }
        Ok(())
    }
}

fn remembered(config: &Config, key: &str) -> Result<String, RpcError> {
    let tab = tab_open::memory(config)?.remembered_tab(key).map_err(stored_error)?.ok_or(RpcError::Unavailable)?;
    Ok(format!("bezbrowser-tab-{tab}"))
}

async fn resume(page: &mut Page, key: &str) -> Result<(), RpcError> {
    if !marker(page, key, false).await { return Err(RpcError::Identity); }
    let Page::ChatGpt(reader) = page else { return Err(RpcError::Identity) };
    reader.resume_verified_blank();
    page.connection().mark_reusable();
    Ok(())
}

async fn restore(config: &Config, key: &str) -> Result<Page, RpcError> {
    let mut page = Page::attach(config, &remembered(config, key)?).await?;
    if let Err(error) = resume(&mut page, key).await {
        page.release().await;
        return Err(error);
    }
    Ok(page)
}


// Only invoke after a proven pre-click refusal of an existing draft; ordinary
// missing/foreign reservations still cannot silently allocate a new writer.
pub(super) async fn replace_for_refusal(config: &Config, key: &str) -> Result<Page, RpcError> {
    let mut page=tab_open::open(config,super::super::tab_choice::Intent::Fresh).await?;
    let bound=async {
        let target=page.target().strip_prefix("bezbrowser-tab-").and_then(|s|s.parse().ok()).ok_or(RpcError::Identity)?;
        if !marker(&mut page,key,true).await { return Err(RpcError::Unavailable); }
        resume(&mut page,key).await?;
        tab_open::memory(config)?.remember_tab(key,target).map_err(stored_error)
    }.await;
    if let Err(error)=bound { page.release().await; return Err(error); }
    Ok(page)
}
