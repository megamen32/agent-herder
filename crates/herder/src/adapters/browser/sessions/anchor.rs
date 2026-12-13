use super::{Config, Page, RpcError, Sessions};
use crate::adapters::{cdp::CdpError, chatgpt::ChatGptReadError};

fn missing_anchor(error: &ChatGptReadError) -> bool {
    matches!(error, ChatGptReadError::Cdp(CdpError::TabNotFound))
}

impl Sessions {
    /// A restarted worker can have a conversation tab but no home tab.
    pub(in crate::adapters::browser) async fn open_existing_send(config: &Config, id: &str) -> Result<Self, RpcError> {
        use super::{DraftState, SessionId, stored_error};
        use super::super::{tab_choice::Intent, tab_open};
        let draft;
        let (remote, target) = match config.provider.parse_id(id)? {
            SessionId::Remote(remote) => (remote, None),
            SessionId::Draft(key) => {
                draft = Self::store(config).get(&key).map_err(stored_error)?;
                if draft.state != DraftState::Admitted { return Err(RpcError::Unavailable); }
                (draft.remote_id.as_deref().ok_or(RpcError::Identity)?, draft.target_id.as_deref())
            }
        };
        let mut page = match target {
            Some(target) => Page::attach(config, target).await?,
            None => tab_open::open(config, Intent::Conversation(remote)).await?,
        };
        if !matches!(page.on_route(config.provider, remote).await, Ok(true)) {
            page.release().await;
            return Err(RpcError::Identity);
        }
        page.connection().mark_reusable();
        Self::with_anchor(config, page)
    }

    pub(super) fn store(config: &Config) -> super::DraftStore {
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

    // Only an explicit create can replace a vanished anchor. No draft or input exists yet.
    pub(super) async fn verify_create_anchor(&mut self, config: &Config) -> Result<(), RpcError> {
        if let Page::ChatGpt(page) = &mut self.anchor
            && config.bezbrowser.is_some()
        {
            match page.verify_account_pin().await {
                Err(error) if missing_anchor(&error) => {
                    self.anchor = Page::anchor(config).await?;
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
