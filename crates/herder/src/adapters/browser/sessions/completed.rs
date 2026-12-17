use super::super::{tab_choice::TabFact, tab_memory::TabMemory, tab_open};
use super::*;
use std::collections::BTreeMap;
mod observation;
mod policy;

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

    pub(super) async fn messages_for_remote(
        &mut self,
        config: &Config,
        remote: &str,
        session: &str,
        limit: usize,
    ) -> Result<Value, RpcError> {
        let writing = writer_owns_route(
            self.writer.as_ref().map(|(route, _)| route.as_str()),
            remote,
        );
        let rows = if writing {
            self.writer
                .as_mut()
                .ok_or(RpcError::Unavailable)?
                .1
                .messages(remote, session, limit)
                .await?
        } else if let Some(target) = self.saved_target(config, remote)?
            && target != self.anchor.target()
            // Chrome can restore the same conversation under a new tab id.
            && !self.anchor.on_route(config.provider, remote).await?
        {
            // The page cache belongs to the mounted conversation, not the owner's anchor.
            let mut page = mounted_page(config, remote).await?.ok_or(RpcError::Missing)?;
            let result = page.messages(remote, session, limit).await;
            page.release().await;
            result?
        } else {
            self.anchor.messages(remote, session, limit).await?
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

async fn mounted_page(config: &Config, remote: &str) -> Result<Option<Page>, RpcError> {
    use crate::adapters::chatgpt::passive::{observe_cached, PassiveError};
    observe_cached(
        config.bezbrowser.clone().ok_or(RpcError::Unavailable)?,
        config.identity.clone(),
        config.browser_id.as_deref().ok_or(RpcError::Unavailable)?,
        remote,
        &config.scope,
    ).await.map(|page| page.map(|reader| Page::ChatGpt(reader.into_reader())))
        .map_err(|error| match error {
            PassiveError::Transport => RpcError::Unavailable,
            PassiveError::AccountChanged | PassiveError::Duplicate => RpcError::Identity,
        })
}

#[derive(Debug, PartialEq)]
struct Candidate<'a> {
    tab: u64,
    remote: &'a str,
    answer: &'a str,
    read_at: u64,
}

fn candidates<'a>(
    entries: &'a BTreeMap<String, u64>,
    tabs: &[TabFact<'_>],
    browser: &str,
) -> Vec<Candidate<'a>> {
    let mut ready = Vec::new();
    for (key, &read_at) in entries {
        let Some((remote, answer)) = key.strip_prefix("idle:").and_then(|s| s.split_once(':'))
        else {
            continue;
        };
        if !valid_route(remote) || !valid_route(answer) {
            continue;
        }
        for tab in tabs.iter().filter(|t| {
            t.browser == browser
                && t.origin == "https://chatgpt.com"
                && t.path.strip_prefix("/c/") == Some(remote)
                && !t.leased
                && t.owner.is_none()
                && entries.get("anchor") != Some(&t.id)
        }) {
            ready.push(Candidate {
                tab: tab.id,
                remote,
                answer,
                read_at,
            });
        }
    }
    ready.sort_by_key(|c| (c.read_at, c.tab));
    ready
}

pub(in crate::adapters::browser) async fn make_room(
    config: &Config,
    tabs: &[TabFact<'_>],
    memory: &TabMemory,
) -> Result<(), RpcError> {
    let entries = memory.snapshot().map_err(stored_error)?;
    let browser = config.browser_id.as_deref().ok_or(RpcError::Unavailable)?;
    let drafts = Sessions::store(config).list().map_err(stored_error)?;
    for candidate in candidates(&entries, tabs, browser) {
        let Candidate {
            tab,
            remote,
            answer,
            read_at,
        } = candidate;
        let target = format!("bezbrowser-tab-{tab}");
        let Some(draft) = policy::binding(&drafts, remote, tab, Some(&entries)) else {
            continue;
        };
        let Ok(mut page) = Page::attach(config, &target).await else {
            continue;
        };
        // A stale tab number, newer turn or hand-written draft must veto eviction under the lease.
        let idle = format!("idle:{remote}:{answer}");
        if memory.remembered_tab(&idle).ok().flatten() != Some(read_at)
            || !page
                .connection()
                .evaluate(observation::READ)
                .await
                .is_ok_and(|v| observation::eligible(&v, &draft.id, remote, answer))
        {
            page.release().await;
            continue;
        }
        if memory
            .remember_tab(&format!("evicted:{remote}"), tab)
            .is_err()
        {
            page.release().await;
            return Err(RpcError::Unavailable);
        }
        let closed = page.connection().close_idle(tab).await;
        page.release().await;
        closed.map_err(|_| RpcError::Unavailable)?;
        let _ = memory.forget_tab(&idle);
        return Ok(());
    }
    Err(RpcError::TabLimit(leased_idle(&entries, tabs, browser, &drafts)))
}

// Historical evidence for the operator only; never authorizes a close or lease transfer.
fn leased_idle(entries: &BTreeMap<String, u64>, tabs: &[TabFact<'_>], browser: &str, drafts: &[Draft]) -> [u32; 8] {
    let mut ids = [0; 8];
    let mut next = 0;
    for tab in tabs {
        let Some(remote) = tab.path.strip_prefix("/c/") else { continue };
        let Ok(id) = u32::try_from(tab.id) else { continue };
        if tab.browser != browser || tab.origin != "https://chatgpt.com" || !tab.leased
            || tab.owner.is_some() || entries.get("anchor") == Some(&tab.id) || ids.contains(&id)
            || !valid_route(remote) || policy::binding(drafts, remote, tab.id, Some(entries)).is_none() {
            continue;
        }
        let prefix = format!("idle:{remote}:");
        if entries.keys().any(|key| key.strip_prefix(&prefix).is_some_and(valid_route)) {
            ids[next] = id;
            next += 1;
            if next == ids.len() { break; }
        }
    }
    ids
}

// Only an explicit send may restore an evicted chat. History reads never open a tab.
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
    if !policy::absent(&listing, config.browser_id.as_deref(), tab, remote) {
        return Err(RpcError::Unavailable);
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

#[test]
fn lru_excludes_leased_manual_and_foreign_tabs() {
    let tab = |id, path| TabFact {
        id,
        path,
        browser: "b",
        origin: "https://chatgpt.com",
        leased: false,
        owner: None,
    };
    let tabs = [
        tab(9, "/c/old"),
        tab(1, "/c/recent"),
        tab(2, "/c/old"),
        TabFact {
            leased: true,
            ..tab(3, "/c/busy")
        },
        tab(4, "/c/manual"),
        TabFact {
            browser: "other",
            ..tab(5, "/c/foreign")
        },
    ];
    let entries = [("recent", 50), ("old", 10), ("busy", 1), ("foreign", 2)]
        .into_iter()
        .map(|(r, t)| (format!("idle:{r}:answer"), t))
        .collect();
    assert_eq!(
        candidates(&entries, &tabs, "b")
            .iter()
            .map(|c| c.tab)
            .collect::<Vec<_>>(),
        vec![2, 9, 1]
    );
}
