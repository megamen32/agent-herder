use super::*;

impl Sessions {
    pub(in crate::adapters::browser) async fn attachment(
        &mut self,
        config: &Config,
        id: &str,
        message: &str,
        file: &str,
    ) -> Result<BrowserAttachment, RpcError> {
        let (remote, _) = self
            .bound_route(config.provider, id)?
            .ok_or(RpcError::Missing)?;
        self.anchor.attachment(&remote, message, file).await
    }

    pub(in crate::adapters::browser) async fn cancel(
        &mut self,
        config: &Config,
        id: &str,
        input: &str,
    ) -> Result<bool, RpcError> {
        self.anchor.verify_scope(config).await?;
        let Some((remote, saved_target)) = self.bound_route(config.provider, id)? else {
            return Ok(false);
        };
        self.take_up(config, &remote).await;
        if let Some(hint) = &self.answer_ready
            && hint.binding.conversation == remote
            && let Some(active) = &hint.active
        {
            active.stop();
        }
        if let Some((route, page)) = &mut self.writer
            && route == &remote
        {
            match page.on_route(config.provider, &remote).await {
                Ok(true) => return page.cancel(&remote, input).await,
                Ok(false) | Err(RpcError::Unavailable) => self.release_writer().await,
                Err(error) => return Err(error),
            }
        }
        if self.anchor.on_route(config.provider, &remote).await? {
            return self.anchor.cancel(&remote, input).await;
        }
        if let Some(target) = saved_target.filter(|t| t != self.anchor.target())
            && let Ok(mut page) = Page::attach(config, &target).await
        {
            match page.on_route(config.provider, &remote).await {
                Ok(true) => {
                    let result = page.cancel(&remote, input).await;
                    page.release().await;
                    return result;
                }
                Ok(false) => page.release().await,
                Err(error) => {
                    page.release().await;
                    return Err(error);
                }
            }
        }
        let target = self.anchor.existing_target(config, &remote).await?;
        let mut page = Page::attach(config, &target).await?;
        let result = page.cancel(&remote, input).await;
        page.release().await;
        result
    }

    /// Never navigate a pinned or reattached tab. Only a newly created private
    /// working tab can be opened on an off-screen conversation.
    pub(super) async fn writer_for(
        &mut self,
        config: &Config,
        remote: &str,
        target: Option<&str>,
    ) -> Result<&mut Page, RpcError> {
        self.take_up(config, remote).await;
        if let Some((route, page)) = &mut self.writer
            && route == remote
        {
            match page.on_route(config.provider, remote).await {
                Ok(true) => {
                    return self
                        .writer
                        .as_mut()
                        .map(|(_, page)| page)
                        .ok_or(RpcError::Unavailable);
                }
                Ok(false) | Err(RpcError::Unavailable) => self.release_writer().await,
                Err(error) => return Err(error),
            }
        }
        if self.anchor.on_route(config.provider, remote).await? {
            return Ok(&mut self.anchor);
        }
        let mut page = None;
        let bound = self.saved_target(config, remote)?;
        let target = target.or(bound.as_deref());
        if let Some(target) = target.filter(|t| *t != self.anchor.target())
            && let Ok(mut attached) = Page::attach(config, target).await
        {
            match attached.on_route(config.provider, remote).await {
                Ok(true) => page = Some(attached),
                Ok(false) => attached.release().await,
                Err(error) => {
                    attached.release().await;
                    return Err(error);
                }
            }
        }
        let page = match page {
            Some(page) => page,
            None if config.bezbrowser.is_some() && config.provider == Provider::ChatGpt => {
                match completed::reopen(config, &self.drafts, remote).await? {
                    Some(page) => page,
                    None => match super::super::tab_open::open(config, super::super::tab_choice::Intent::Conversation(remote)).await {
                        Ok(page) => page,
                        // Nobody has the chat open (closed, evicted without a note): open it in a tab of ours.
                        Err(RpcError::Missing | RpcError::Unavailable) => match completed::attach_showing(config, remote).await {
                            Some(page) => page,
                            None => completed::open_chat_tab(config, remote).await?,
                        },
                        Err(error) => return Err(error),
                    },
                }
            }
            None => {
                let mut fresh = Page::create(config).await?;
                if let Err(error) = fresh.open_conversation(remote).await {
                    fresh.close_created().await;
                    return Err(error);
                }
                fresh
            }
        };
        self.release_writer().await;
        Ok(&mut self.writer.insert((remote.to_owned(), page)).1)
    }

    /// Only after a proven pre-input refusal: never select the refused target again.
    async fn alternate_writer(&mut self, config: &Config, remote: &str, broken: &str) -> Result<&mut Page, RpcError> {
        self.release_writer().await;
        if self.anchor.target() != broken && self.anchor.on_route(config.provider, remote).await.unwrap_or(false) {
            return Ok(&mut self.anchor);
        }
        let listing = super::super::tab_open::list_tabs(config).await?;
        let tabs = text_binding::tabs_on(&listing, config.browser_id.as_deref(), remote);
        let free = |id: u64| !listing["leases"].as_array().into_iter().flatten().any(|lease| lease["tabId"] == id)
            && !listing["tabs"].as_array().into_iter().flatten().any(|tab| (tab["tabId"] == id || tab["id"] == id) && tab["leased"] == true);
        let mut selected = None;
        for tab in tabs.into_iter().filter(|id| free(*id)).filter(|id| format!("bezbrowser-tab-{id}") != broken).take(3) {
            let target = format!("bezbrowser-tab-{tab}");
            if target == self.anchor.target() { continue; }
            let Ok(mut page) = Page::attach(config, &target).await else { continue };
            if matches!(page.on_route(config.provider, remote).await, Ok(true)) {
                selected = Some(page);
                break;
            }
            page.release().await;
        }
        let page = match selected {
            Some(page) => page,
            None => completed::open_chat_tab(config, remote).await?,
        };
        Ok(&mut self.writer.insert((remote.to_owned(), page)).1)
    }

    pub(in crate::adapters::browser) async fn send(
        &mut self,
        config: &Config,
        id: &str,
        input: &str,
        text: &str,
        files: &[BrowserAttachment],
        recovery: Option<&RecoveryInput>, model: Option<&str>,
    ) -> Result<String, BrowserSubmitError> {
        self.send_armed(config, id, input, text, files, recovery, model, None).await
    }

    /// `journal`: the row of this send in the journal. Between the page's list of the chat's prompts and the click it is
    /// marked, so that one read of the chat settles the send when its receipt never comes.
    pub(in crate::adapters::browser) async fn send_armed(
        &mut self,
        config: &Config,
        id: &str,
        input: &str,
        text: &str,
        files: &[BrowserAttachment],
        recovery: Option<&RecoveryInput>, model: Option<&str>,
        journal: Option<&super::super::protocol::admission::Journal>,
    ) -> Result<String, BrowserSubmitError> {
        use BrowserSubmitError::{BeforeSend, Unknown};
        self.foreign_warning = None;
        self.foreign_copy = None;
        let normalized = (config.provider == Provider::ChatGpt).then(|| normalize::normalize(text));
        let text = normalized.as_deref().unwrap_or(text);
        // A message that turns the commands on has the instruction in front of its task.
        let instructed = (config.provider == Provider::ChatGpt).then(|| crate::application::text_commands::ask::with_instruction(text));
        let text = instructed.as_deref().unwrap_or(text);
        let deadline = poll_deadline();
        if recovery.is_some() && !config.provider.supports_guarded_recovery() {
            return Err(BeforeSend);
        }
        let session = config.provider.parse_id(id).map_err(|_| BeforeSend)?;
        self.verify_send_anchor(config)
            .await
            .map_err(|_| BrowserSubmitError::Refused(super::super::Refusal::Scope))?;
        let draft;
        let (remote, target, native_id) = match session {
            SessionId::Remote(remote) => (remote, None, remote),
            SessionId::Draft(key) => {
                if config.provider == Provider::ChatGpt && self.drafts.get(&key).is_ok_and(|draft| draft.state != DraftState::Pending) {
                    self.recover_foreign_on_access(config, &key).await;
                }
                draft = self.drafts.get(&key).map_err(|_| BeforeSend)?;
                match (&draft.state, draft.remote_id.as_deref()) {
                    (DraftState::Pending, None) if recovery.is_none() => {
                        self.restore_if_needed(config, &key).await.map_err(|_| BeforeSend)?;
                        self.model = self.session_model(config.provider, &key, model);
                        let sent = self.first(config, deadline, &key, input, text, files).await;
                        if sent.is_ok() && let Ok(Draft { remote_id: Some(remote), .. }) = self.drafts.get(&key) {
                            self.expect_text_run(config, &remote, id, text, sent.as_deref().ok());
                        }
                        return sent;
                    }
                    (DraftState::Admitted, Some(remote)) => (remote, draft.target_id.as_deref(), draft.id.as_str()),
                    _ if recovery.is_some() => return Err(BeforeSend),
                    _ => return Err(Unknown),
                }
            }
        };
        // A task is written into on the page of its Dot: the tab is the Dot's, the place is the task's.
        let task = super::tasks::known(config, remote).and_then(|seen| seen.task);
        if task.is_none() && crate::adapters::chatgpt::dot_tasks::is_session(remote) {
            return Err(BeforeSend);
        }
        let place = task.as_ref().map_or_else(|| remote.to_owned(), crate::adapters::chatgpt::dot_tasks::place);
        let remote = task.as_ref().map_or(remote, |task| task.dot.as_str());
        let model = self.session_model(config.provider, native_id, model);
        let model = model.as_deref();
        let writer = match super::super::page::SENDING.scope(true, self.writer_for(config, remote, target)).await {
            Ok(writer) => writer,
            Err(error) => {
                crate::adapters::chatgpt::diag_emit(&format!("chatgpt send not started: no writer for the chat, cause={}", writer_cause(error)));
                // Nothing was sent, and the caller is told why when the cause is one it can act on.
                return Err(writer_refusal(error));
            }
        };
        completed::invalidate(config, remote).map_err(|_| BeforeSend)?;
        // A status poll must not hand out the idle read that was kept before this send.
        super::super::protocol::quiet_poll::forget(remote);
        let broken = writer.target().to_owned();
        // The click may land the final text: the journal marks it, before the click.
        let mut mark = journal.map(|journal| move |before: &[String], _: &str| -> Result<(), BrowserSubmitError> {
            journal.mark(config, before, text);
            Ok(())
        });
        let mut submitted = Box::pin(submit_on_page(writer, config.provider, remote, &place, text, files, recovery, model, mark.as_mut())).await;
        let ordinary = config.provider == Provider::ChatGpt && config.bezbrowser.is_some()
            && task.is_none() && !crate::adapters::chatgpt::dots::is_session(remote) && recovery.is_none()
            && Instant::now() < deadline;
        let mut replacement = None;
        if retry_other_tab(submitted.0.as_ref().err().copied(), ordinary, submitted.1.is_some()) {
            crate::adapters::chatgpt::diag_emit("chatgpt editor unavailable before input; trying another tab once");
            if let Ok(another) = Box::pin(super::super::page::SENDING.scope(true, self.alternate_writer(config, remote, &broken))).await {
                replacement = Some(another.target().to_owned());
                submitted = Box::pin(submit_on_page(another, config.provider, remote, &place, text, files, recovery, model, mark.as_mut())).await;
            }
        }
        let (submitted, warning) = submitted;
        let (confirmed, message) = submitted?;
        if confirmed != place || !super::super::valid_label(&message) {
            return Err(Unknown);
        }
        // The successful alternate belongs to this exact chat. Update only its unique, still-current binding;
        // a contended or changed record must not turn a confirmed delivery into a refusal or another send.
        if let Some(new) = replacement && let Ok(drafts) = self.drafts.list() {
            let mut matching = drafts.iter().filter(|draft| draft.state == DraftState::Admitted && draft.remote_id.as_deref() == Some(remote));
            if let Some(draft) = matching.next() && matching.next().is_none() && draft.target_id.as_deref() == Some(broken.as_str())
                && self.drafts.retarget(&draft.id, &broken, &new).is_err() {
                crate::adapters::chatgpt::diag_emit("chatgpt alternate tab binding update refused after confirmed send");
            }
        }
        if let Some(mut warning) = warning {
            if let Some(previous) = self.foreign_warning.take() { warning["previous_warning"] = previous; }
            self.foreign_warning = Some(warning);
        }
        if task.is_none() { self.expect_text_run(config, remote, id, text, Some(message.as_str())); }
        observed::record(config, remote, BrowserActivity::Busy, observed::Kind::Sent); Ok(message)
    }

    fn session_model(&self, provider: Provider, id: &str, requested: Option<&str>) -> Option<String> {
        if provider == Provider::ChatGpt {
            // The native id is stable even when a draft acquires a provider URL or moves tabs.
            match self.drafts.model_preference(id, requested) {
                Ok(choice) => return choice,
                Err(_) => crate::adapters::chatgpt::diag_emit("chatgpt session model preference unavailable"),
            }
        }
        requested.map(str::to_owned)
    }

    /// One read of the chat for a send whose click was marked and whose receipt never came: what the chat shows, decided.
    /// Only the page's own answer: a refused read stays a refusal, for rows made up from what a stream carried may lack
    /// the very prompt in question, and "it is not there" sends again.
    pub(in crate::adapters::browser) async fn landed(
        &mut self,
        config: &Config,
        id: &str,
        mark: &super::super::drafts::Mark,
    ) -> Result<super::super::drafts::Landed, RpcError> {
        let (remote, _) = self.bound_route(config.provider, id)?.ok_or(RpcError::Missing)?;
        let remote = remote.as_str();
        let rows = self.read_messages_for_remote(config, (remote, remote), id, 200).await?;
        let busy = self.read_activity(config, remote, None).await? != BrowserActivity::Idle;
        Ok(super::super::drafts::landed(mark, &rows, busy))
    }
}

/// Only an ordinary ChatGPT editor preflight refusal proves that no text or attachment was entered.
fn retry_other_tab(error: Option<BrowserSubmitError>, ordinary: bool, warning: bool) -> bool {
    ordinary && !warning && error == Some(BrowserSubmitError::Refused(super::super::Refusal::Editor))
}

/// `mark`: called with the chat's prompts once the page listed them, before anything is typed.
async fn submit_on_page<A: FnMut(&[String], &str) -> Result<(), BrowserSubmitError>>(
    writer: &mut Page, provider: Provider, remote: &str, place: &str, text: &str,
    files: &[BrowserAttachment], recovery: Option<&RecoveryInput>, model: Option<&str>, mark: Option<&mut A>,
) -> (Result<(String, String), BrowserSubmitError>, Option<Value>) {
    let sent_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    writer.set_model(model);
    let submitted = writer
        .submit(Some(place), text, files, recovery, mark.map(|mark| mark as &mut dyn FnMut(&[String], &str) -> Result<(), BrowserSubmitError>))
        .await;
    // Keep the tab's lease for a running or possibly admitted turn (including unknown receipt).
    if matches!(submitted, Ok(_) | Err(BrowserSubmitError::Unknown)) && provider.reports_turn_end(remote) {
        writer.connection().hold_for_turn(remote, sent_ms);
    }
    (submitted, writer.take_dot_warning())
}

#[test]
fn retry_other_tab_requires_a_definite_editor_preflight_refusal() {
    use crate::adapters::browser::Refusal;
    use BrowserSubmitError::*;
    for (error, ordinary, warning, expected) in [
        (Some(Refused(Refusal::Editor)), true, false, true),
        (Some(Refused(Refusal::Editor)), false, false, false),
        (Some(Refused(Refusal::Editor)), true, true, false),
        (Some(Refused(Refusal::Fill)), true, false, false),
        (Some(Refused(Refusal::Click)), true, false, false),
        (Some(Unknown), true, false, false),
        (Some(BeforeSend), true, false, false),
        (None, true, false, false),
    ] { assert_eq!(retry_other_tab(error, ordinary, warning), expected); }
}

/// Pure: why no tab could take a send, named for the diag (the refusal itself stays `browser_before_send`).
pub(super) fn writer_cause(error: RpcError) -> &'static str {
    match error {
        RpcError::TabAsk | RpcError::TabLimit(_) => "tab_capacity",
        RpcError::Unavailable => "browser_unavailable",
        RpcError::Identity => "tab_identity",
        RpcError::Missing => "chat_missing",
        RpcError::RateLimited(_) => "rate_limited",
        _ => "other",
    }
}

/// Pure: what a send that found no writer tab is refused for. Capacity and identity name themselves; anything else stays the
/// general `BeforeSend`.
pub(super) fn writer_refusal(error: RpcError) -> BrowserSubmitError {
    use super::super::Refusal;
    match error {
        RpcError::TabAsk | RpcError::TabLimit(_) => BrowserSubmitError::Refused(Refusal::TabCapacity),
        RpcError::Identity => BrowserSubmitError::Refused(Refusal::TabIdentity),
        _ => BrowserSubmitError::BeforeSend,
    }
}

#[cfg(test)]
mod cause_tests {
    use super::{BrowserSubmitError, RpcError, writer_cause, writer_refusal};

    #[test]
    fn table_the_cause_of_a_send_without_a_writer_is_named() {
        for (error, cause) in [
            (RpcError::TabAsk, "tab_capacity"),
            (RpcError::TabLimit([0; 8]), "tab_capacity"),
            (RpcError::Unavailable, "browser_unavailable"),
            (RpcError::Identity, "tab_identity"),
            (RpcError::Missing, "chat_missing"),
            (RpcError::RateLimited(Some(1)), "rate_limited"),
            (RpcError::Parse, "other"),
        ] {
            assert_eq!(writer_cause(error), cause, "{error:?}");
        }
    }

    #[test]
    fn table_a_send_without_a_writer_is_refused_for_a_reason_the_caller_can_act_on() {
        use super::super::super::Refusal;
        for (error, expected) in [
            (RpcError::TabAsk, BrowserSubmitError::Refused(Refusal::TabCapacity)),
            (RpcError::TabLimit([0; 8]), BrowserSubmitError::Refused(Refusal::TabCapacity)),
            (RpcError::Identity, BrowserSubmitError::Refused(Refusal::TabIdentity)),
            (RpcError::Unavailable, BrowserSubmitError::BeforeSend),
            (RpcError::Missing, BrowserSubmitError::BeforeSend),
        ] {
            assert_eq!(writer_refusal(error), expected, "{error:?}");
        }
        assert_eq!(BrowserSubmitError::Refused(Refusal::TabCapacity).refusal_reason(), Some("browser_tab_capacity"));
        assert_eq!(BrowserSubmitError::Refused(Refusal::TabIdentity).refusal_reason(), Some("browser_tab_identity"));
    }
}
