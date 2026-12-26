use super::*;

impl Sessions {
    pub(in crate::adapters::browser) async fn open(config: &Config) -> Result<Self, RpcError> {
        let anchor = Page::anchor(config).await?;
        Self::with_anchor(config, anchor)
    }

    pub(super) fn with_anchor(config: &Config, mut anchor: Page) -> Result<Self, RpcError> {
        let drafts = Self::store(config);
        drafts.recover_orphaned_sends();
        Ok(Self {
            anchor_slot: anchor::Slot::new(config, &mut anchor),
            anchor,
            drafts,
            foreign_warning: None,
            foreign_copy: None, model: None,
            writer: None,
            at_tools: Default::default(),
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
        for (_, page) in self.at_tools { page.release().await; }
        if matches!(&self.anchor, Page::ChatGpt(_)) && self.anchor.connection().reusable() { self.anchor.release().await; } else { self.anchor.close_created().await; }
    }

    pub(super) async fn release_writer(&mut self) {
        if let Some((chat, page)) = self.writer.take() {
            if let Some(hint) = &mut self.answer_ready
                && hint.binding.target == page.target()
                && let Some(active) = &hint.active
            {
                active.stop();
                hint.retired.push(page);
            } else if page.tools_run() {
                // One tab per chat: an older one had left the chat, else it would have been the writer.
                if let Some(old) = self.at_tools.insert(chat, page) {
                    old.release().await;
                }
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
            &draft.title,
            BrowserActivity::Idle,
            None,
        ))
    }

    pub(in crate::adapters::browser) async fn list(&mut self, config: &Config, limit: usize) -> Result<Value, RpcError> {
        let native = match self.anchor.list(limit).await {
            Err(RpcError::Unavailable | RpcError::Missing) if config.provider == Provider::ChatGpt && config.bezbrowser.is_some() => Vec::new(),
            result => result?,
        };
        // A Dot named here is remembered like one the page listed: its tasks are looked at too.
        super::super::seen_chats::take_in_dots(config, &native);
        Self::listing(config, limit, native)
    }

    /// What the store alone says about a draft: the answer for a status read while a write holds the runner.
    /// A chat that is not a draft needs its tab, so it is unavailable.
    pub(in crate::adapters::browser) fn local_row(config: &Config, id: &str) -> Result<Value, RpcError> {
        let SessionId::Draft(key) = config.provider.parse_id(id)? else { return Err(RpcError::Unavailable) };
        let draft = Self::store(config).get(&key).map_err(stored_error)?;
        let activity = local_activity(&draft);
        let mut row = observed::session(config, id, &draft.title, activity, draft.remote_id.as_deref());
        declare_draft_attachment(config, id, &draft, &mut row);
        super::messages::mark_openable(config, &draft, activity, &mut row);
        Ok(row)
    }

    pub(in crate::adapters::browser) fn listing(config: &Config, limit: usize, native: Vec<String>) -> Result<Value, RpcError> {
        let drafts = Self::store(config).list().map_err(stored_error)?;
        let bound: HashSet<_> = drafts.iter().filter_map(|d| d.remote_id.as_deref()).collect();
        let mut chats = super::super::seen_chats::known(config);
        for id in native {
            chats.entry(id).or_default();
        }
        let local = drafts.iter().map(|d| {
            let id = config.provider.public_draft(d);
            let mut row = observed::session(config, &id, &d.title, local_activity(d), d.remote_id.as_deref());
            declare_draft_attachment(config, &id, d, &mut row);
            row
        });
        let remote = chats
            .iter()
            .filter(|(id, _)| valid_route(id) && !bound.contains(id.as_str()))
            .map(|(id, seen)| Self::seen_row(config, id, seen));
        Ok(Value::Array(local.chain(remote).take(limit).collect()))
    }

    fn seen_row(config: &Config, id: &str, seen: &super::super::seen_chats::Seen) -> Value {
        let title = crate::domain::session_title::session_title(seen.title.as_deref(), None, id);
        let mut row = observed::session(config, &config.provider.public_route(id), &title, BrowserActivity::Unknown, Some(id));
        // No tab of ours shows it: a send opens the chat, a listing never does.
        if row["status"] == "unknown" && config.bezbrowser.is_some() {
            row["meta"]["noOpenTab"] = json!(true);
        }
        super::tasks::decorate(config, id, &mut row);
        super::super::seen_chats::describe(config, row, seen)
    }

    /// The chats and Dots the account's own lists named: what herder may register without being asked.
    pub(in crate::adapters::browser) async fn inventory(config: &Config) -> Value {
        let chats = super::super::seen_chats::refresh(config).await;
        super::tasks::look_behind(config, &chats);
        Self::unbound(config, &chats)
    }

    /// The same without waiting for the browser: the answer while a write holds the runner. The next one knows more.
    pub(in crate::adapters::browser) fn known_inventory(config: &Config) -> Value {
        super::super::seen_chats::refresh_behind(config);
        Self::unbound(config, &super::super::seen_chats::known(config))
    }

    fn unbound(config: &Config, chats: &super::super::seen_chats::Chats) -> Value {
        let bound: HashSet<_> = Self::store(config).list().unwrap_or_default().into_iter().filter_map(|draft| draft.remote_id).collect();
        Value::Array(chats.iter().filter(|(id, _)| !bound.contains(*id)).map(|(id, seen)| Self::seen_row(config, id, seen)).collect())
    }

    /// The row of a chat herder knows only from the account's lists, when no tab shows it: none is opened for it.
    pub(in crate::adapters::browser) async fn untouched_row(config: &Config, id: &str) -> Option<Value> {
        let row = Self::listed_row(config, id)?;
        let Ok(SessionId::Remote(remote)) = config.provider.parse_id(id) else { return None };
        super::completed::tab_showing(config, remote).await.is_none().then_some(row)
    }

    /// `None` for a chat that a draft is bound to and for one nobody listed.
    pub(in crate::adapters::browser) fn listed_row(config: &Config, id: &str) -> Option<Value> {
        let Ok(SessionId::Remote(remote)) = config.provider.parse_id(id) else { return None };
        let chats = super::super::seen_chats::known(config);
        let seen = chats.get(remote)?;
        let bound = Self::store(config).list().ok()?.iter().any(|draft| draft.remote_id.as_deref() == Some(remote));
        (!bound).then(|| {
            let mut row = Self::seen_row(config, remote, seen);
            row["id"] = json!(id);
            row
        })
    }
}
