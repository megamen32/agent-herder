use super::*;

impl Sessions {
    pub(super) async fn activity(
        &mut self,
        config: &Config,
        id: &str,
        target: Option<&str>,
    ) -> Result<BrowserActivity, RpcError> {
        // Native state remains authoritative and does not wait behind an
        // optional observer on this sequential AHAP connection.
        let read = self.read_activity(config, id, target).await?;
        let status = self.text_status(id, read);
        observed::record(config, id, status, observed::Kind::Observed);
        let binding = self.answer_binding(config, id);
        if let Some(hint) = &mut self.answer_ready
            && let Some(active) = &mut hint.active
        {
            active.refresh(false).await;
        }
        let same = self
            .answer_ready
            .as_ref()
            .is_some_and(|hint| binding.as_ref() == Some(&hint.binding));
        let phase = self
            .answer_ready
            .as_ref()
            .map_or(HintPhase::Empty, AnswerReadyState::phase);
        match hint_lifecycle(
            phase,
            binding.is_some(),
            status == BrowserActivity::Busy,
            same,
        ) {
            HintAction::Start => {
                let (Some(binding), Some(mcp)) = (binding, config.bezbrowser.clone()) else {
                    return Ok(status);
                };
                if !same {
                    self.answer_ready = Some(AnswerReadyState {
                        binding,
                        cursor: 0,
                        state: Value::Null,
                        unavailable: false,
                        active: None,
                        retired: Vec::new(),
                    });
                }
                if let Some(hint) = &mut self.answer_ready {
                    hint.active = Some(OwnedHint::start(
                        mcp,
                        hint.binding.lease.clone(),
                        id.to_owned(),
                        hint.cursor,
                        hint.state.clone(),
                    ));
                }
            }
            HintAction::Stop => {
                if let Some(active) = self
                    .answer_ready
                    .as_ref()
                    .and_then(|hint| hint.active.as_ref())
                {
                    active.stop();
                }
            }
            HintAction::Consume { recheck, disable } => {
                self.consume_hint(disable).await;
                if recheck {
                    // A hint only asks for a fresh authoritative read. It never
                    // supplies Idle, text, completion or a cancellation result.
                    let page = match &mut self.writer {
                        Some((route,page)) if route==id => page,
                        _ => &mut self.anchor,
                    };
                    let rechecked = page.activity(id).await.ok().map(|read| self.text_status(id, read));
                    if let Some(value) = rechecked { observed::record(config, id, value, observed::Kind::Observed); }
                    return Ok(native_hint_recheck_status(status, rechecked));
                }
            }
            HintAction::Keep | HintAction::FallBack | HintAction::Retain => {}
        }
        Ok(status)
    }

    pub(super) async fn read_activity(
        &mut self,
        config: &Config,
        id: &str,
        target: Option<&str>,
    ) -> Result<BrowserActivity, RpcError> {
        let chatgpt_bridge = config.provider == Provider::ChatGpt && config.bezbrowser.is_some();
        self.release_finished_writer(config).await;
        self.take_up(config, id).await;
        if let Some((route, page)) = &mut self.writer
            && route == id
        {
            if chatgpt_bridge && page.on_route(config.provider, id).await != Ok(true) {
                self.release_writer().await;
            } else {
                match page.activity(id).await {
                    Err(RpcError::Unavailable) => self.release_writer().await,
                    result => return result,
                }
            }
        }
        // An existing runner can have an anchor unrelated to this request.
        // On the bridge read the conversation's own tab before shared inventory.
        if chatgpt_bridge {
            let saved = match target {
                Some(target) => Some(target.to_owned()),
                None => self.saved_target(config, id)?,
            };
            if let Some(target) = saved
                && let Some(status) = self.activity_on_saved_tab(config, id, &target).await?
            {
                return Ok(status);
            }
        }
        let status = self.anchor.activity(id).await?;
        if status == BrowserActivity::Unknown && !chatgpt_bridge
            && let Some(target) = target
            && let Some(status) = self.activity_on_saved_tab(config, id, target).await?
        {
            return Ok(status);
        }
        // No saved tab of ours: a tab of the profile that shows the chat can still be asked (the page, not the site).
        if status == BrowserActivity::Unknown && chatgpt_bridge
            && let Some(tab) = super::completed::tab_showing(config, id).await
            && let Ok(mut page) = Page::attach(config, &format!("bezbrowser-tab-{tab}")).await
        {
            let seen = match page.on_route(config.provider, id).await {
                Ok(true) => page.activity(id).await.ok(),
                _ => None,
            };
            page.release().await;
            if let Some(observed) = seen {
                return Ok(observed);
            }
        }
        Ok(status)
    }

    async fn activity_on_saved_tab(
        &mut self, config: &Config, id: &str, target: &str,
    ) -> Result<Option<BrowserActivity>, RpcError> {
        if target == self.anchor.target() {
            return Ok(None);
        }
        let Ok(mut page) = Page::attach(config, target).await else { return Ok(None) };
        let activity = match page.on_route(config.provider, id).await {
            Ok(true) => page.activity(id).await.map(Some),
            Ok(false) => Ok(None),
            Err(error) => Err(error),
        };
        if matches!(activity, Ok(Some(_))) {
            self.cache_writer(config, id, page).await;
        } else {
            page.release().await;
        }
        activity
    }

}
