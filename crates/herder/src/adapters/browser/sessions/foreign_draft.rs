use super::*;
use crate::adapters::browser::{
    Refusal,
    drafts::foreign::{ForeignDraft, ForeignRecovery},
};
use std::cell::Cell;
#[path = "foreign_confirmation.rs"]
mod confirmation;
pub(crate) use confirmation::{Producer, notify_deepseek_notice};
use confirmation::{Answer, Question};

pub(super) const RESTORE_BUDGET: Duration = Duration::from_secs(8);

#[path = "foreign_draft_plan.rs"]
mod plan;
pub(super) use plan::receipt_input_matches;
use plan::{
    ForeignDraftPlan, foreign_draft_plan, refused_restore, restoration_allowed,
    should_prepare_foreign,
};

fn warning(drafts: &DraftStore, key: &str, code: &str, text: Option<&str>) -> Value {
    let path = drafts.foreign_path(key).ok();
    let saved = drafts.load_foreign(key).ok().flatten();
    let path = path.filter(|_| {
        saved
            .as_ref()
            .is_some_and(|copy| text.is_none_or(|t| copy.text == t))
    });
    json!({"code":code,"path":path,"text":text})
}

fn archive_warning(
    drafts: &DraftStore,
    key: &str,
    copy: &ForeignDraft,
    warnings: &mut Option<Value>,
) -> bool {
    let Ok((path, synced)) = drafts.archive_matching_foreign(key, copy) else {
        return false;
    };
    record_warning(
        warnings,
        json!({"code": if synced {
            "chatgpt_foreign_draft_restore_unverified"
        } else {
            "chatgpt_foreign_draft_restore_failed"
        }, "path":path}),
    );
    true
}

fn record_warning(slot: &mut Option<Value>, value: Value) {
    // Keep earlier warnings when the restore produces a more important one.
    // Never log the foreign draft text.
    crate::qlog!(
        "{}",
        json!({"code":value["code"],"path":value["path"],"request_id":value["request_id"]})
    );
    let mut value = value;
    if let Some(previous) = slot.take() {
        value["previous_warning"] = previous;
    }
    *slot = Some(value);
}

async fn operation(
    page: &mut Page,
    action: &str,
    text: Option<&str>,
    prior: Option<&str>,
) -> Option<Value> {
    let Page::ChatGpt(reader) = page else {
        return None;
    };
    reader.foreign_draft(action, text, prior).await.ok()
}

async fn save_and_clear(
    page: &mut Page,
    drafts: &DraftStore,
    attempt: &FirstSend<'_>,
    active: &mut Option<ForeignDraft>,
    warnings: &mut Option<Value>,
) -> Result<(), BrowserSubmitError> {
    use BrowserSubmitError::Refused;
    let key = attempt.key;
    let nonce =
        crate::adapters::browser::drafts::new_uuid().map_err(|_| BrowserSubmitError::BeforeSend)?;
    let value = operation(page, "capture", None, Some(&nonce))
        .await
        .unwrap_or(Value::Null);
    let (text, ask) = match foreign_draft_plan(&value, None) {
        ForeignDraftPlan::Empty => return Ok(()),
        ForeignDraftPlan::Save(text) => (Some(text), None),
        ForeignDraftPlan::Ask(question, text) => (text, Some(question)),
        ForeignDraftPlan::RefuseSaveFailed => unreachable!(),
    };
    if let Some(question) = ask {
        let until = attempt
            .deadline
            .checked_sub(Duration::from_secs(35))
            .unwrap_or(attempt.deadline)
            .min(Instant::now() + Duration::from_secs(45));
        let answer = confirmation::ask(attempt.config, key, &nonce, question, until).await;
        if answer != Answer::Continue {
            let code = match answer {
                Answer::Cancel => "chatgpt_foreign_draft_cancelled",
                Answer::Unavailable => "chatgpt_foreign_draft_confirmation_unavailable",
                _ => "chatgpt_foreign_draft_confirmation_pending",
            };
            let mut value = warning(drafts, key, code, None);
            value["request_id"] = json!(nonce);
            record_warning(warnings, value);
            return Err(Refused(match answer {
                Answer::Cancel => Refusal::ForeignDraftCancelled,
                Answer::Unavailable => Refusal::ForeignDraftConfirmationUnavailable,
                _ => Refusal::ForeignDraftConfirmationPending,
            }));
        }
    }
    if let Some(text) = text {
        let copy = match drafts.save_foreign(key, text, attempt.text) {
            Ok(copy) => copy,
            Err(_) => {
                debug_assert_eq!(
                    foreign_draft_plan(&value, Some(false)),
                    ForeignDraftPlan::RefuseSaveFailed
                );
                // No backup was confirmed for this text. Never advertise
                // the path of a different (older) recovery record.
                record_warning(
                    warnings,
                    json!({"code":"chatgpt_foreign_draft_save_failed","path":null}),
                );
                return Err(Refused(Refusal::ForeignDraftSaveFailed));
            }
        };
        *active = Some(copy);
    }
    let cleared = if let Some(question) = ask {
        let consent = if question == Question::Attachments {
            "attachments"
        } else {
            "unreadable"
        };
        operation(page, "discard", Some(consent), Some(&nonce)).await
    } else {
        operation(
            page,
            "clear",
            active.as_ref().map(|c| c.text.as_str()),
            Some(&nonce),
        )
        .await
    };
    if cleared.as_ref().is_some_and(|v| v["status"] == "cleared") {
        if let Some(question) = ask {
            record_warning(
                warnings,
                warning(
                    drafts,
                    key,
                    if question == Question::Attachments {
                        "chatgpt_foreign_draft_attachments_discarded"
                    } else {
                        "chatgpt_foreign_draft_unreadable"
                    },
                    None,
                ),
            );
        }
        return Ok(());
    }
    if cleared.is_none()
        && !operation(page, "fence", None, None)
            .await
            .is_some_and(|v| v["status"] == "fenced")
    {
        record_warning(
            warnings,
            warning(
                drafts,
                key,
                "chatgpt_foreign_draft_clear_failed",
                active.as_ref().map(|c| c.text.as_str()),
            ),
        );
        return Err(BrowserSubmitError::BeforeSend);
    }
    // No click is possible at this stage; preserve the old snapshot. A later
    // baseline still enforces empty composer and exact account/route.
    record_warning(
        warnings,
        warning(
            drafts,
            key,
            "chatgpt_foreign_draft_clear_failed",
            active.as_ref().map(|c| c.text.as_str()),
        ),
    );
    Ok(())
}

pub(super) struct FirstSend<'a> {
    pub config: &'a Config,
    pub key: &'a str,
    pub input: &'a str,
    pub text: &'a str,
    pub files: &'a [BrowserAttachment],
    pub deadline: Instant,
    pub target: &'a str,
}

pub(super) async fn submit_first(
    page: &mut Page,
    drafts: &DraftStore,
    attempt: FirstSend<'_>,
    armed: &Cell<bool>,
    active: &mut Option<ForeignDraft>,
    warnings: &mut Option<Value>,
) -> Result<(String, String), BrowserSubmitError> {
    use BrowserSubmitError::{BeforeSend, Unknown};
    let FirstSend {
        config: _,
        key,
        input,
        text,
        files,
        deadline,
        target,
    } = attempt;
    let mut arm = |boundary: &[String], ticket: &str| {
        drafts
            .arm_chatgpt(key, input, text, ticket, target, boundary.to_vec())
            .inspect(|_| armed.set(true))
            .map_err(|_| BeforeSend)
    };
    let submitted = timeout_at(deadline, async {
        let prior = drafts.baseline_proof(deadline);
        let mut result = page.submit_first(text, files, prior, &mut arm).await;
        // A foreign draft was refused before the submission ticket was armed.
        // Do not run a second send after any possible click.
        if should_prepare_foreign(&result, armed.get()) {
            save_and_clear(page, drafts, &attempt, active, warnings).await?;
            result = page
                .submit_first(
                    text,
                    files,
                    drafts.baseline_proof(deadline),
                    &mut arm,
                )
                .await;
        }
        result
    })
    .await;
    submitted.unwrap_or_else(|_| {
        if armed.get() {
            Err(Unknown)
        } else {
            Err(BeforeSend)
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ForeignRefusal {
    None,
    Restored,
    Retained,
}

// When nothing was submitted, the original home tab is still the safest
// restore destination. Never switch to a second tab to overwrite a newer draft.
pub(super) async fn restore_refused(
    page: &mut Page,
    drafts: &DraftStore,
    key: &str,
    prompt: &str,
    armed: bool,
    result: &Result<(String, String), BrowserSubmitError>,
    active: &mut Option<ForeignDraft>,
    warnings: &mut Option<Value>,
) -> ForeignRefusal {
    if !refused_restore(result) {
        return ForeignRefusal::None;
    }
    let copy = match active
        .take()
        .map_or_else(|| drafts.load_foreign(key), |copy| Ok(Some(copy)))
    {
        Ok(None) => return ForeignRefusal::None,
        Ok(Some(copy)) => copy,
        Err(_) => return ForeignRefusal::Retained,
    };
    let prior = (armed && copy.matches_prompt(prompt)).then_some(prompt);
    let restored = timeout_at(
        Instant::now() + RESTORE_BUDGET,
        operation(page, "restore", Some(&copy.text), prior),
    )
    .await
    .is_ok_and(|value| value.is_some_and(|v| v["status"] == "restored"));
    if restored && archive_warning(drafts, key, &copy, warnings) {
        ForeignRefusal::Restored
    } else {
        *active = Some(copy);
        ForeignRefusal::Retained
    }
}

impl Sessions {
    pub(in crate::adapters::browser) fn take_foreign_warning(&mut self) -> Option<Value> {
        self.foreign_warning.take()
    }

    pub(super) fn warn_retained_foreign(&mut self, key: &str) {
        record_warning(
            &mut self.foreign_warning,
            warning(
                &self.drafts,
                key,
                "chatgpt_foreign_draft_restore_failed",
                self.foreign_copy.as_ref().map(|c| c.text.as_str()),
            ),
        );
    }

    pub(super) fn foreign_warning(&mut self, key: &str, code: &str) {
        let copy = self.drafts.load_foreign(key).ok().flatten();
        record_warning(
            &mut self.foreign_warning,
            warning(
                &self.drafts,
                key,
                code,
                copy.as_ref().map(|c| c.text.as_str()),
            ),
        );
    }

    // Reuse an existing home anchor if available. Otherwise the BezBrowser
    // allocator enforces the shared eight-tab limit, and may refuse creation.
    // No navigation of the sending/receipt tab is needed.
    async fn restore_in_home(&mut self, config: &Config, copy: &ForeignDraft) -> bool {
        let deadline = Instant::now() + RESTORE_BUDGET;
        let on_home = timeout_at(deadline, self.anchor.connection().href())
            .await
            .is_ok_and(|href| href.is_ok_and(|href| href == "https://chatgpt.com/"));
        // A different home editor has no proof that an equal prompt was
        // written by the confirmed attempt. Only empty or already-restored
        // text is eligible here; same-tab refusal has its own proof.
        if on_home {
            return timeout_at(
                deadline,
                operation(&mut self.anchor, "restore", Some(&copy.text), None),
            )
            .await
            .is_ok_and(|value| value.is_some_and(|v| v["status"] == "restored"));
        }
        let fresh = timeout_at(deadline, async {
            if config.bezbrowser.is_some() {
                crate::adapters::browser::tab_open::open(
                    config,
                    crate::adapters::browser::tab_choice::Intent::Anchor,
                )
                .await
            } else {
                Page::create(config).await
            }
        })
        .await;
        let Ok(Ok(mut page)) = fresh else {
            return false;
        };
        // Keep ownership outside the timed operation so cancellation of
        // readback cannot leak an acquired tab/lease.
        let restored = timeout_at(
            deadline,
            operation(&mut page, "restore", Some(&copy.text), None),
        )
        .await
        .is_ok_and(|value| value.is_some_and(|v| v["status"] == "restored"));
        let _ = timeout_at(Instant::now() + Duration::from_secs(2), async {
            if config.bezbrowser.is_some() {
                page.release().await;
            } else {
                page.close_created().await;
            }
        })
        .await;
        restored
    }

    async fn restore_copy(&mut self, config: &Config, key: &str, copy: ForeignDraft) -> bool {
        if self.restore_in_home(config, &copy).await
            && archive_warning(&self.drafts, key, &copy, &mut self.foreign_warning)
        {
            true
        } else {
            record_warning(
                &mut self.foreign_warning,
                warning(
                    &self.drafts,
                    key,
                    "chatgpt_foreign_draft_restore_failed",
                    Some(&copy.text),
                ),
            );
            false
        }
    }

    // A previous process may have stopped after saving/clearing the draft.
    // Never overwrite its backup. Restore only into an empty or identical
    // home composer before allowing a new first-send attempt.
    pub(super) async fn restore_previous_foreign(
        &mut self,
        config: &Config,
        key: &str,
    ) -> Result<(), BrowserSubmitError> {
        match self.drafts.load_foreign(key) {
            Ok(None) => Ok(()),
            Ok(Some(copy)) => {
                if self.restore_copy(config, key, copy).await {
                    Ok(())
                } else {
                    Err(BrowserSubmitError::Refused(Refusal::Recovery))
                }
            }
            Err(_) => {
                self.foreign_warning(key, "chatgpt_foreign_draft_restore_failed");
                Err(BrowserSubmitError::Refused(Refusal::Recovery))
            }
        }
    }

    pub(super) async fn finish_foreign(
        &mut self,
        config: &Config,
        key: &str,
        result: &Result<String, BrowserSubmitError>,
    ) {
        if self.foreign_copy.is_none()
            && self.foreign_warning.as_ref().is_some_and(|w| {
                matches!(
                    w["code"].as_str(),
                    Some(
                        "chatgpt_foreign_draft_restore_failed"
                            | "chatgpt_foreign_draft_restore_pending"
                    )
                )
            })
        {
            return;
        }
        let copy = self
            .foreign_copy
            .take()
            .map_or_else(|| self.drafts.load_foreign(key), |copy| Ok(Some(copy)));
        match copy {
            Ok(None) => (),
            Ok(Some(copy)) if restoration_allowed(result) => {
                self.restore_copy(config, key, copy).await;
            }
            Ok(Some(copy)) => record_warning(
                &mut self.foreign_warning,
                warning(
                    &self.drafts,
                    key,
                    "chatgpt_foreign_draft_restore_pending",
                    Some(&copy.text),
                ),
            ),
            Err(_) => self.foreign_warning(key, "chatgpt_foreign_draft_restore_failed"),
        }
    }

    pub(super) async fn recover_foreign_on_access(&mut self, config: &Config, key: &str) {
        let Ok(_lease) = self.drafts.home_lease() else {
            return;
        };
        let copy = match self.drafts.load_foreign(key) {
            Ok(Some(copy)) => copy,
            Ok(None) => return,
            Err(_) => {
                self.foreign_warning(key, "chatgpt_foreign_draft_restore_failed");
                return;
            }
        };
        match self.drafts.foreign_recovery(key) {
            Ok(ForeignRecovery::Restore) => {
                self.restore_copy(config, key, copy).await;
            }
            Ok(ForeignRecovery::RestoreConfirmed) => {
                let attempt = self
                    .drafts
                    .get(key)
                    .ok()
                    .and_then(|draft| draft.chatgpt_attempt);
                if attempt
                    .as_ref()
                    .is_some_and(|a| copy.matches_prompt(&a.text))
                {
                    self.restore_copy(config, key, copy).await;
                } else {
                    self.foreign_warning(key, "chatgpt_foreign_draft_restore_failed");
                }
            }
            Ok(ForeignRecovery::Reconcile) => {
                // The old process no longer holds the home lease. Preserve the
                // witnessed target and make the existing receipt path eligible.
                let _ = self.drafts.uncertain(key);
                self.foreign_warning(key, "chatgpt_foreign_draft_restore_pending");
            }
            Ok(ForeignRecovery::Wait) => (),
            Err(_) => self.foreign_warning(key, "chatgpt_foreign_draft_restore_failed"),
        }
    }

    // Receipt recovery runs in a different process after an ambiguous send.
    // Do not touch any browser state until the native receipt is durable.
    pub(super) async fn restore_confirmed_foreign(
        &mut self,
        config: &Config,
        key: &str,
        prompt: Option<&str>,
    ) {
        let Ok(_lease) = self.drafts.home_lease() else {
            return;
        };
        match self.drafts.load_foreign(key) {
            Ok(Some(copy)) if prompt.is_some_and(|text| copy.matches_prompt(text)) => {
                self.restore_copy(config, key, copy).await;
            }
            Ok(Some(_)) => self.foreign_warning(key, "chatgpt_foreign_draft_restore_failed"),
            Ok(None) => (),
            Err(_) => self.foreign_warning(key, "chatgpt_foreign_draft_restore_failed"),
        }
    }
}
