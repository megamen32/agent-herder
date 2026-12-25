use super::{BrowserSubmitError, Config, Draft, Page, RpcError, Sessions, stored_error, valid_route};
use crate::adapters::browser::{tab_choice::Intent, tab_open, valid_label};
use crate::adapters::{cdp::CdpError, chatgpt::ChatGptReadError};

fn missing_anchor(error: &ChatGptReadError) -> bool {
    matches!(error, ChatGptReadError::Cdp(CdpError::TabNotFound))
}

fn evict_before_open(reserved: usize) -> bool { reserved >= 3 }
// The profile stayed full after evicting and waiting: herder's own unsent drafts go next.
fn retry_open(error: RpcError, reserved: usize) -> bool { matches!(error, RpcError::Unavailable | RpcError::TabAsk) && reserved > 0 }

#[test]
fn reservation_eviction_decisions() {
    for (count, expected) in [(0, false), (2, false), (3, true), (4, true)] {
        assert_eq!(evict_before_open(count), expected);
    }
    for (error, count, expected) in [(RpcError::Unavailable, 0, false), (RpcError::Unavailable, 1, true), (RpcError::TabAsk, 0, false), (RpcError::TabAsk, 1, true), (RpcError::Identity, 2, false)] {
        assert_eq!(retry_open(error, count), expected);
    }
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Bind(String, String),
    Reset(BrowserSubmitError, bool),
    Uncertain,
}

fn outcome(result: Result<(String, String), BrowserSubmitError>, armed: bool, cleared: bool) -> Outcome {
    match result {
        Ok((remote, message)) if valid_route(&remote) && valid_label(&message) => Outcome::Bind(remote, message),
        Err(error @ (BrowserSubmitError::BeforeSend | BrowserSubmitError::Refused(_))) => Outcome::Reset(error, armed && !cleared),
        _ => Outcome::Uncertain,
    }
}

pub(super) enum Slot {
    Fresh,
    Reserved(String),
    Reader,
}

impl Slot {
    pub(super) fn new(config: &Config, page: &mut Page) -> Self {
        if config.bezbrowser.is_some() && matches!(page, Page::ChatGpt(_)) && page.connection().owns_target() {
            Self::Fresh
        } else {
            Self::Reader
        }
    }

    pub(super) fn matches(&self, key: &str) -> bool {
        matches!(self, Self::Reserved(id) if id == key)
    }
}

impl Sessions {
    async fn evict_reserved(&mut self, config: &Config) -> Result<(), RpcError> {
        for key in self.reserved.keys() {
            super::reservation::invalidate(config, key).map_err(|_| RpcError::Unavailable)?;
        }
        for (_, page) in self.reserved.drain() { page.close_created().await; }
        Ok(())
    }

    /// Tabs this runner keeps a page on: the anchor, the writer and reserved drafts.
    pub(super) fn held_tabs(&self) -> Vec<u64> {
        std::iter::once(&self.anchor)
            .chain(self.reserved.values())
            .chain(self.writer.iter().map(|(_, page)| page))
            .filter_map(|page| page.target().strip_prefix("bezbrowser-tab-").and_then(|id| id.parse().ok()))
            .collect()
    }

    pub(super) async fn reserve_draft(&mut self, config: &Config, title: &str) -> Result<Draft, RpcError> {
        if config.bezbrowser.is_none() || !matches!(self.anchor, Page::ChatGpt(_)) {
            return self.drafts.create(title).map_err(stored_error);
        }
        if matches!(self.anchor_slot, Slot::Fresh) {
            let draft = super::reservation::reserve(config, &self.drafts, title, &mut self.anchor).await?;
            self.anchor_slot = Slot::Reserved(draft.id.clone());
            return Ok(draft);
        }
        // A finished conversation's tab frees its slot and lease before a new one is opened.
        self.release_finished_writer(config).await;
        if evict_before_open(self.reserved.len()) { self.evict_reserved(config).await?; }
        let mut page = match tab_open::open_holding(config, Intent::Fresh, &self.held_tabs()).await {
            Ok(page) => page,
            Err(error) if retry_open(error, self.reserved.len()) => {
                self.evict_reserved(config).await?;
                tab_open::open_now(config, Intent::Fresh, &self.held_tabs()).await?
            }
            // Our own reader lease can hide the only eligible completed tab.
            Err(RpcError::TabAsk) if self.yield_completed_reader(config).await => {
                tab_open::open_now(config, Intent::Fresh, &self.held_tabs()).await?
            }
            Err(error) => return Err(error),
        };
        match super::reservation::reserve(config, &self.drafts, title, &mut page).await {
            Ok(draft) => {
                self.reserved.insert(draft.id.clone(), page);
                Ok(draft)
            }
            Err(error) => {
                page.close_created().await;
                Err(error)
            }
        }
    }

    pub(super) async fn finish_anchor(
        &mut self, config: &Config, key: &str, deadline: super::Instant, text: &str, armed: bool,
        submitted: Result<(String, String), BrowserSubmitError>,
    ) -> Result<String, BrowserSubmitError> {
        use BrowserSubmitError::{BeforeSend, Refused, Unknown};
        let cleared = armed && matches!(submitted, Err(BeforeSend | Refused(_))) && self.anchor.clear_home_draft(text).await;
        match outcome(submitted, armed, cleared) {
            Outcome::Bind(remote, message) => {
                self.anchor_slot = Slot::Reader;
                self.drafts.bind(key, &remote, &message, self.anchor.target()).map_err(|_| Unknown)?;
                super::observed::record(config, &remote, super::BrowserActivity::Busy, super::observed::Kind::Sent);
                Ok(message)
            }
            Outcome::Reset(error, discard) => {
                if discard {
                    self.anchor_slot = Slot::Reader;
                    super::reservation::invalidate(config, key)?;
                    super::reservation::discard(&mut self.anchor).await;
                }
                self.drafts.reset(key).map_err(|_| Unknown)?;
                Err(error)
            }
            Outcome::Uncertain => {
                self.anchor_slot = Slot::Reader;
                let ticket = self.drafts.get(key).ok().and_then(|d| d.chatgpt_attempt?.ticket);
                if let Some(ticket) = ticket
                    && let Ok(Some(remote)) = self.anchor.first_send_route(&ticket, deadline).await
                    && valid_route(&remote)
                {
                    let _ = self.drafts.uncertain_chatgpt(key, &remote);
                } else {
                    let _ = self.drafts.uncertain(key);
                }
                Err(Unknown)
            }
        }
    }

    pub(in crate::adapters::browser) fn cached_route(config: &Config, id: &str) -> Result<String, RpcError> {
        match config.provider.parse_id(id)? {
            super::SessionId::Remote(remote) => Ok(remote.to_owned()),
            super::SessionId::Draft(key) => Self::store(config).get(&key)
                .map_err(super::stored_error)?.remote_id.ok_or(RpcError::Missing),
        }
    }

    pub(in crate::adapters::browser) fn store(config: &Config) -> super::DraftStore {
        use super::DraftStore;
        let identity = &config.identity;
        let drafts = DraftStore::new(
            &config.home, config.provider.name(), &config.scope,
            config.bezbrowser_namespace.as_deref().unwrap_or(&config.endpoint),
            &identity.node_id, &identity.instance_id, &identity.browser_context_id,
        );
        match config.bezbrowser_legacy_namespace.as_deref() {
            Some(endpoint) => drafts.with_legacy_target_binding(&DraftStore::target_binding(
                config.provider.name(), &config.scope, endpoint,
                &identity.node_id, &identity.instance_id, &identity.browser_context_id,
            )),
            None => drafts,
        }
    }

    pub(in crate::adapters::browser) async fn open_read_only(config: &Config) -> Result<Self, RpcError> {
        let anchor = super::super::tab_open::existing_anchor(config).await?;
        Self::with_anchor(config, anchor)
    }

    pub(in crate::adapters::browser) async fn verify_anchor(&mut self, config: &Config) -> Result<(), RpcError> {
        self.anchor.verify_scope(config).await
    }

    /// A send may replace a vanished anchor too (somebody closed that tab): without it every later send of the runner
    /// is refused. Not while the anchor holds a reserved draft: that draft is lost with its tab.
    pub(super) async fn verify_send_anchor(&mut self, config: &Config) -> Result<(), RpcError> {
        if matches!(self.anchor_slot, Slot::Reserved(_)) {
            return self.anchor.verify_scope(config).await;
        }
        self.verify_create_anchor(config).await
    }

    // Only an explicit create or send can replace a vanished anchor. No draft or input exists yet.
    pub(super) async fn verify_create_anchor(&mut self, config: &Config) -> Result<(), RpcError> {
        if let Page::ChatGpt(page) = &mut self.anchor
            && config.bezbrowser.is_some()
        {
            match page.verify_account_pin().await {
                Err(error) if missing_anchor(&error) => {
                    self.anchor = Page::anchor(config).await?;
                    self.anchor_slot = Slot::new(config, &mut self.anchor);
                    return Ok(());
                }
                Err(error) => return Err(error.into()),
                Ok(()) if page.account_scope() == config.scope => return Ok(()),
                Ok(()) => return Err(RpcError::Identity),
            }
        }
        self.anchor.verify_scope(config).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_clean_refusal_can_reuse_an_armed_slot() {
        use BrowserSubmitError::{BeforeSend, Unknown};
        for (armed, cleared, discard) in [(false, false, false), (true, false, true), (true, true, false)] {
            assert_eq!(outcome(Err(BeforeSend), armed, cleared), Outcome::Reset(BeforeSend, discard));
            assert_eq!(outcome(Err(Unknown), armed, cleared), Outcome::Uncertain);
        }
    }

    #[test]
    fn missing_anchor_requires_an_explicit_missing_tab() {
        use ChatGptReadError::*;
        for (error, replace) in [
            (Cdp(CdpError::TabNotFound), true),
            (Cdp(CdpError::InvalidIdentity), false),
            (Cdp(CdpError::Protocol), false),
            (Cdp(CdpError::OutcomeUnknown { request_id: 1 }), false),
            (AccountMismatch, false),
            (ProviderStatus(404), false),
        ] {
            assert_eq!(missing_anchor(&error), replace);
        }
    }
}
