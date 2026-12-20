use super::*;

impl Sessions {
    pub(in crate::adapters::browser) async fn open(config: &Config) -> Result<Self, RpcError> {
        let anchor = Page::anchor(config).await?;
        Self::with_anchor(config, anchor)
    }

    pub(super) fn with_anchor(config: &Config, mut anchor: Page) -> Result<Self, RpcError> {
        let drafts = Self::store(config);
        Ok(Self {
            anchor_slot: anchor::Slot::new(config, &mut anchor),
            anchor,
            drafts,
            foreign_warning: None,
            foreign_copy: None, model: None,
            writer: None,
            reserved: Default::default(),
            answer_ready: None,
            retired_releases: Vec::new(),
        })
    }

    pub(in crate::adapters::browser) async fn close(mut self) {
        for (_, page) in self.reserved.drain() { page.release().await; }
        let _ = self.wait_retired_releases(Instant::now()+CLEANUP_BUDGET).await;
        if let Some((_, page)) = self.writer {
            page.release().await;
        }
        if matches!(&self.anchor, Page::ChatGpt(_)) && self.anchor.connection().reusable() { self.anchor.release().await; } else { self.anchor.close_created().await; }
    }

    pub(super) async fn release_writer(&mut self) {
        if let Some((_, page)) = self.writer.take() {
            if let Some(hint) = &mut self.answer_ready
                && hint.binding.target == page.target()
                && let Some(active) = &hint.active
            {
                active.stop();
                hint.retired.push(page);
            } else {
                page.release().await;
            }
        }
    }

    /// Only explicit shutdown may wait for an unfinished optional observation.
    /// A failed cleanup receipt keeps the Sessions record and its leases intact.
    pub(in crate::adapters::browser) async fn prepare_close(&mut self) -> Result<(), RpcError> {
        if let Some(hint) = &mut self.answer_ready
            && let Some(active) = &mut hint.active
        {
            active.settle().await;
            if active.receipt().is_none() {
                return Err(RpcError::Unavailable);
            }
        }
        self.consume_hint(false).await;
        self.wait_retired_releases(Instant::now()+CLEANUP_BUDGET).await
    }

    pub(super) async fn wait_retired_releases(&mut self, deadline: Instant) -> Result<(), RpcError> {
        while let Some(task) = self.retired_releases.last_mut() {
            if timeout_at(deadline, task).await.is_err() {
                return Err(RpcError::Unavailable);
            }
            self.retired_releases.pop();
        }
        Ok(())
    }

    pub(super) async fn consume_hint(&mut self, disable: bool) {
        let Some(hint) = &mut self.answer_ready else {
            return;
        };
        let Some(receipt) = hint.active.as_ref().and_then(OwnedHint::receipt).cloned() else {
            return;
        };
        hint.cursor = receipt.cursor;
        hint.state = receipt.state;
        hint.unavailable = disable;
        hint.active = None;
        let retired = std::mem::take(&mut hint.retired);
        self.retired_releases.retain(|task|!task.is_finished());
        for page in retired {
            self.retired_releases.push(tokio::spawn(async move { page.release().await; }));
        }
    }

    pub(super) fn answer_binding(&mut self, config: &Config, id: &str) -> Option<AnswerReadyBinding> {
        let parallel_calls = config.bezbrowser.as_ref()
            .is_some_and(|mcp| mcp.supports_parallel_calls());
        if !hint_transport_allowed(config.provider == Provider::ChatGpt, parallel_calls) {
            return None;
        }
        let page = match &mut self.writer {
            Some((route, page)) if route == id => page,
            _ => &mut self.anchor,
        };
        let lease = page.owned_hint_lease(std::time::Instant::now())?;
        Some(AnswerReadyBinding {
            lease,
            conversation: id.to_owned(),
            target: page.target().to_owned(),
        })
    }

    pub(in crate::adapters::browser) async fn create(&mut self, config: &Config, title: &str) -> Result<Value, RpcError> {
        self.drain_completed_hint().await;
        self.verify_create_anchor(config).await?;
        let draft = self.reserve_draft(config, title).await?;
        Ok(session(
            config,
            &config.provider.public_draft(&draft),
            &titles::draft(config.provider, &draft, None),
            BrowserActivity::Idle,
            None,
        ))
    }

    pub(in crate::adapters::browser) async fn list(&mut self, config: &Config, limit: usize) -> Result<Value, RpcError> {
        let native = match self.anchor.list(limit).await {
            Err(RpcError::Unavailable | RpcError::Missing) if config.provider == Provider::ChatGpt && config.bezbrowser.is_some() => Vec::new(),
            result => result?,
        };
        Self::listing(config, limit, native)
    }

    /// What the store alone says about a draft: the answer for a status read while a write holds the runner.
    /// A chat that is not a draft needs its tab, so it is unavailable.
    pub(in crate::adapters::browser) fn local_row(config: &Config, id: &str) -> Result<Value, RpcError> {
        let SessionId::Draft(key) = config.provider.parse_id(id)? else { return Err(RpcError::Unavailable) };
        let draft = Self::store(config).get(&key).map_err(stored_error)?;
        Ok(observed::session(config, id, &titles::draft(config.provider, &draft, None), local_activity(&draft), draft.remote_id.as_deref()))
    }

    pub(in crate::adapters::browser) fn listing(config: &Config, limit: usize, native: Vec<(String, String)>) -> Result<Value, RpcError> {
        let store = Self::store(config);
        let drafts = store.list().map_err(stored_error)?;
        let bound: HashSet<_> = drafts.iter().filter_map(|d| d.remote_id.as_deref()).collect();
        let local = drafts.iter().map(|d| {
            let name = d.remote_id.as_ref().and_then(|route| native.iter().find(|(id, _)| id == route));
            let title = titles::draft(config.provider, d, name.map(|(_, title)| title.as_str()));
            if let Some((route, raw)) = name && config.provider == Provider::ChatGpt
                && !title.is_empty() && title == raw.trim() && title != d.title
                && store.remember_title(&d.id, route, &title).is_err()
            {
                eprintln!("warning: could not cache conversation title");
            }
            observed::session(
                config,
                &config.provider.public_draft(d),
                &title,
                local_activity(d),
                d.remote_id.as_deref(),
            )
        });
        let remote = native
            .iter()
            .filter(|(id, _)| valid_route(id) && !bound.contains(id.as_str()))
            .map(|(id, name)| {
                observed::session(
                    config,
                    &config.provider.public_route(id),
                    &titles::remote(config.provider, id, name),
                    BrowserActivity::Unknown,
                    Some(id),
                )
            });
        Ok(Value::Array(local.chain(remote).take(limit).collect()))
    }

}
