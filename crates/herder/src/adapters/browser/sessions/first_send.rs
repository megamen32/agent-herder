use super::foreign_draft::{FirstSend, ForeignRefusal};
use super::*;
use crate::adapters::browser::{Refusal, valid_label};

impl Sessions {
    pub(super) async fn first(
        &mut self,
        config: &Config,
        deadline: Instant,
        key: &str,
        input: &str,
        text: &str,
        files: &[BrowserAttachment],
    ) -> Result<String, BrowserSubmitError> {
        use BrowserSubmitError::BeforeSend;
        let _home = if config.provider == Provider::ChatGpt {
            let until = (Instant::now() + super::lease_wait::QUEUE_WAIT).min(deadline);
            Some(super::lease_wait::acquire(until, || self.drafts.home_lease()).await.map_err(|_| BeforeSend)?)
        } else {
            None
        };
        if config.provider == Provider::ChatGpt {
            self.restore_previous_foreign(config, key).await?;
        }
        let send_deadline = if config.provider == Provider::ChatGpt {
            deadline - super::foreign_draft::RESTORE_BUDGET
        } else {
            deadline
        };
        let result = self
            .first_attempt(config, send_deadline, key, input, text, files)
            .await;
        // Definite pre-click refusals already restored (or retained) the
        // backup on the exact sending tab. Do not retry in another tab after
        // a lost restore/fence response.
        if config.provider == Provider::ChatGpt
            && matches!(result, Ok(_) | Err(BrowserSubmitError::Unknown))
        {
            self.finish_foreign(config, key, &result).await;
        }
        self.foreign_copy = None;
        result
    }

    async fn first_attempt(
        &mut self,
        config: &Config,
        deadline: Instant,
        key: &str,
        input: &str,
        text: &str,
        files: &[BrowserAttachment],
    ) -> Result<String, BrowserSubmitError> {
        use BrowserSubmitError::{BeforeSend, Unknown};
        self.drafts.begin(key).map_err(|_| Unknown)?;
        let use_anchor = self.anchor_slot.matches(key);
        let reserved = if use_anchor {
            Ok(None)
        } else if config.provider == Provider::ChatGpt && config.bezbrowser.is_some() {
            self.reserved.remove(key).map(Some).ok_or(RpcError::Missing)
        } else {
            Page::create(config).await.map(Some)
        };
        let mut owned = match reserved {
            Ok(page) => page,
            Err(_) => {
                self.drafts.reset(key).map_err(|_| Unknown)?;
                return Err(BrowserSubmitError::Refused(Refusal::Page));
            }
        };
        let fresh = owned.as_mut().unwrap_or(&mut self.anchor);
        let sent_ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
        fresh.set_model(self.model.as_deref());
        let target = fresh.target().to_owned();
        // Set only after the attempt is durably armed; a later read error must
        // never be mistaken for "nothing could have been sent".
        let armed = std::cell::Cell::new(false);
        let submitted = match &mut *fresh {
            Page::Zai(page) => {
                let target = page.identity().target_id.clone();
                page.submit_with_ticket(None, text, files, |ticket| {
                    self.drafts
                        .arm_zai(key, input, &target, ticket)
                        .map_err(|_| BeforeSend)
                })
                .await
            }
            Page::DeepSeek(page) if files.is_empty() => page.submit_message(None, text).await,
            Page::DeepSeek(_) => Err(BeforeSend),
            page @ Page::ChatGpt(_) => {
                super::foreign_draft::submit_first(
                    page,
                    &self.drafts,
                    FirstSend {
                        config,
                        key,
                        input,
                        text,
                        files,
                        deadline,
                        target: &target,
                    },
                    &armed,
                    &mut self.foreign_copy,
                    &mut self.foreign_warning,
                )
                .await
            }
        };
        // The new chat's turn keeps the tab's lease until the page's `done` (see `page::hold`), not only until the chat is bound.
        if let Ok((remote, _)) = &submitted && valid_route(remote) && config.provider.reports_turn_end(remote) {
            fresh.connection().hold_for_turn(remote, sent_ms);
        }
        let foreign_refusal = if config.provider == Provider::ChatGpt {
            super::foreign_draft::restore_refused(
                fresh,
                &self.drafts,
                key,
                text,
                armed.get(),
                &submitted,
                &mut self.foreign_copy,
                &mut self.foreign_warning,
            )
            .await
        } else {
            ForeignRefusal::None
        };
        // A failed restore must not run #443 cleanup against the restored
        // owner's text or discard a home tab containing the owner's new edit.
        if foreign_refusal != ForeignRefusal::None {
            let replace = config.bezbrowser.is_some()
                && foreign_refusal == ForeignRefusal::Retained
                && !timeout_at(
                    Instant::now() + Duration::from_secs(2),
                    fresh.connection().href(),
                )
                .await
                .is_ok_and(|r| r.is_ok_and(|href| href == "https://chatgpt.com/"));
            if foreign_refusal == ForeignRefusal::Retained {
                self.warn_retained_foreign(key);
            }
            // Preserve the existing reservation on a confirmed pre-click refusal.
            // A non-home writer only gets replaced after an exact no-submit reset.
            match owned {
                Some(fresh) if config.bezbrowser.is_some() && !replace => {
                    self.reserved.insert(key.to_owned(), fresh);
                }
                Some(fresh) if foreign_refusal == ForeignRefusal::Restored => {
                    fresh.close_created().await
                }
                Some(fresh) => fresh.release().await,
                None => (),
            }
            self.drafts.reset(key).map_err(|_| Unknown)?;
            if replace && let Ok(replacement) = reservation::replace_for_refusal(config, key).await
            {
                if self.anchor_slot.matches(key) {
                    self.anchor_slot = anchor::Slot::Reader;
                }
                self.reserved.insert(key.to_owned(), replacement);
            }
            return Err(submitted.err().unwrap_or(Unknown));
        }
        let Some(mut fresh) = owned else {
            return self
                .finish_anchor(config, key, deadline, text, armed.get(), submitted)
                .await;
        };
        match submitted {
            Ok((remote, message)) if valid_route(&remote) && valid_label(&message) => {
                self.drafts
                    .bind(key, &remote, &message, fresh.target())
                    .map_err(|_| Unknown)?;
                observed::record(config, &remote, BrowserActivity::Busy, observed::Kind::Sent);
                self.release_writer().await;
                if config.provider == Provider::ChatGpt && config.bezbrowser.is_none() {
                    // The sending tab keeps the sent text as the home draft in
                    // memory and would write it back after any cleanup. Close
                    // it first.
                    // Bounded from now, not from the send deadline, so a fast
                    // confirmed send is not held back by a slow cleanup.
                    let cleanup =
                        (Instant::now() + DRAFT_CLEANUP_BUDGET).min(deadline + CLEANUP_BUDGET);
                    let _ = timeout_at(cleanup, fresh.close_created()).await;
                    // Restore into the same home-tab budget that #443 uses
                    // for cleanup, before reopening the conversation.
                    match self.drafts.load_foreign(key) {
                        Ok(None) if self.foreign_copy.is_none() => {
                            clear_home_draft(config, text, cleanup).await
                        }
                        _ => self.finish_foreign(config, key, &Ok(message.clone())).await,
                    }
                    // Reopen the chat in a fresh tab that loads the cleaned
                    // state, so Stop and the next send find it at once.
                    let reopen =
                        (Instant::now() + DRAFT_CLEANUP_BUDGET).min(deadline + CLEANUP_BUDGET);
                    // Each owner call may run in a new process: record the
                    // new tab, or later status reads cannot find the chat.
                    if let Ok(Ok(page)) =
                        timeout_at(reopen, self.writer_for(config, &remote, None)).await
                    {
                        let reopened_target = page.target().to_owned();
                        let expected = target;
                        let drafts = self.drafts.clone();
                        let key = key.to_owned();
                        let saved = timeout_at(
                            reopen,
                            tokio::task::spawn_blocking(move || {
                                drafts.retarget(&key, &expected, &reopened_target)
                            }),
                        )
                        .await;
                        // A timeout leaves the blocking write in flight. Only a known failure permits cleanup.
                        if matches!(saved, Ok(Ok(Err(_))))
                            && let Some((_, page)) = self.writer.take()
                        {
                            let _ = timeout_at(reopen, page.close_created()).await;
                        }
                    }
                } else {
                    self.writer = Some((remote, fresh));
                }
                Ok(message)
            }
            Err(error @ (BeforeSend | BrowserSubmitError::Refused(_))) => {
                if config.provider == Provider::ChatGpt && config.bezbrowser.is_some() {
                    if !armed.get() || fresh.clear_home_draft(text).await {
                        self.reserved.insert(key.to_owned(), fresh);
                    } else {
                        reservation::invalidate(config, key)?;
                        fresh.close_created().await;
                    }
                } else {
                    fresh.close_created().await;
                }
                self.drafts.reset(key).map_err(|_| Unknown)?;
                if config.bezbrowser.is_none()
                    && should_clear_home_draft(config.provider, armed.get())
                {
                    // A refused first send can leave the filled text as the
                    // shared home draft; it would make every later first send
                    // and chat reopen fail. Nothing was sent, so remove it.
                    let cleanup =
                        (Instant::now() + DRAFT_CLEANUP_BUDGET).min(deadline + CLEANUP_BUDGET);
                    clear_home_draft(config, text, cleanup).await;
                }
                Err(error)
            }
            _ => {
                if let Page::DeepSeek(page) = &fresh && let Some(remote) = page.pending_route().map(str::to_owned) {
                    self.drafts.uncertain(key).map_err(|_| Unknown)?;
                    self.at_tools.insert(remote, fresh);
                    return Err(Unknown);
                }
                if config.provider == Provider::ChatGpt
                    && let Some(ticket) =
                        self.drafts.get(key).ok().and_then(|draft| {
                            draft.chatgpt_attempt.and_then(|attempt| attempt.ticket)
                        })
                    && let Ok(Some(remote)) = fresh.first_send_route(&ticket, deadline).await
                    && valid_route(&remote)
                {
                    let _ = self.drafts.uncertain_chatgpt(key, &remote);
                    let _ = timeout_at(deadline + CLEANUP_BUDGET, self.release_writer()).await;
                    self.writer = Some((remote, fresh));
                    return Err(Unknown);
                }
                // An armed ChatGPT attempt keeps its tab: receipt recovery
                // must reattach to exactly that target, read-only.
                let _ = self.drafts.uncertain(key);
                if should_close_unknown_target(config.provider) && !armed.get() {
                    let _ = timeout_at(deadline + CLEANUP_BUDGET, fresh.close_created()).await;
                }
                Err(Unknown)
            }
        }
    }
}
