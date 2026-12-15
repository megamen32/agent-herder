use super::*;
use crate::adapters::browser::{
    Refusal,
    drafts::foreign::{ForeignDraft, ForeignRecovery},
};
use std::cell::Cell;
#[path = "foreign_confirmation.rs"]
mod confirmation;
use confirmation::{Answer, Question};

pub(super) const RESTORE_BUDGET: Duration = Duration::from_secs(8);

fn restoration_allowed(result: &Result<String, BrowserSubmitError>) -> bool {
    matches!(
        result,
        Ok(_) | Err(BrowserSubmitError::BeforeSend | BrowserSubmitError::Refused(_))
    )
}

#[derive(Debug, PartialEq, Eq)]
enum ForeignDraftPlan {
    Save(String),
    Ask(Question, Option<String>),
    ProceedWithWarning(String),
    Empty,
}

fn foreign_draft_plan(value: &Value, durable: Option<bool>) -> ForeignDraftPlan {
    let text = value["text"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if value["status"] == "empty" {
        return ForeignDraftPlan::Empty;
    }
    if value["reason"] == "attachments" || value["status"] == "attachments" {
        return ForeignDraftPlan::Ask(Question::Attachments, text);
    }
    match (value["status"].as_str(), text, durable) {
        (Some("save"), Some(text), Some(false)) => ForeignDraftPlan::ProceedWithWarning(text),
        (Some("save"), Some(text), _) => ForeignDraftPlan::Save(text),
        (_, text, _) => ForeignDraftPlan::Ask(Question::Unreadable, text),
    }
}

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

fn record_warning(slot: &mut Option<Value>, value: Value) {
    // Keep earlier warnings when the restore produces a more important one.
    // Never log the foreign draft text.
    eprintln!(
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
        ForeignDraftPlan::ProceedWithWarning(_) => unreachable!(),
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
        let copy = match drafts.save_foreign(key, text.clone(), attempt.text) {
            Ok(copy) => copy,
            Err(_) => {
                let ForeignDraftPlan::ProceedWithWarning(text) =
                    foreign_draft_plan(&json!({"status":"save","text":text}), Some(false))
                else {
                    unreachable!()
                };
                record_warning(
                    warnings,
                    warning(drafts, key, "chatgpt_foreign_draft_save_failed", None),
                );
                drafts.foreign_memory(key, text, attempt.text)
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
            None,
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
    use BrowserSubmitError::{BeforeSend, Refused, Unknown};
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
        let mut result = page.submit_first(text, files, input, prior, &mut arm).await;
        // A foreign draft was refused before the submission ticket was armed.
        // Do not run a second send after any possible click.
        if matches!(
            result,
            Err(Refused(
                Refusal::ForeignDraft
                    | Refusal::ForeignDraftAttachments
                    | Refusal::Attachments
                    | Refusal::Draft
            ))
        ) && !armed.get()
        {
            save_and_clear(page, drafts, &attempt, active, warnings).await?;
            result = page
                .submit_first(
                    text,
                    files,
                    input,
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

fn refused_restore(result: &Result<(String, String), BrowserSubmitError>) -> bool {
    matches!(
        result,
        Err(BrowserSubmitError::BeforeSend | BrowserSubmitError::Refused(_))
    )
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
    if restored && drafts.remove_matching_foreign(key, &copy).is_ok() {
        ForeignRefusal::Restored
    } else {
        *active = Some(copy);
        ForeignRefusal::Retained
    }
}

#[test]
fn refused_restore_table() {
    use BrowserSubmitError::*;
    for (result, expected) in [
        (Ok(("route".into(), "message".into())), false),
        (Err(BeforeSend), true),
        (Err(Refused(Refusal::Fill)), true),
        (Err(Unknown), false),
    ] {
        assert_eq!(refused_restore(&result), expected);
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
    async fn restore_in_home(
        &mut self,
        config: &Config,
        copy: &ForeignDraft,
        prior: Option<&str>,
    ) -> bool {
        let deadline = Instant::now() + RESTORE_BUDGET;
        timeout_at(deadline, async {
            let on_home = self
                .anchor
                .connection()
                .href()
                .await
                .is_ok_and(|href| href == "https://chatgpt.com/");
            if on_home {
                return operation(&mut self.anchor, "restore", Some(&copy.text), prior)
                    .await
                    .is_some_and(|value| value["status"] == "restored");
            }
            let fresh = if config.bezbrowser.is_some() {
                crate::adapters::browser::tab_open::open(
                    config,
                    crate::adapters::browser::tab_choice::Intent::Anchor,
                )
                .await
            } else {
                Page::create(config).await
            };
            let Ok(mut page) = fresh else {
                return false;
            };
            let restored = operation(&mut page, "restore", Some(&copy.text), prior)
                .await
                .is_some_and(|value| value["status"] == "restored");
            // Keep the restored composer alive in a managed tab. Direct CDP
            // uses the existing shared home-draft persistence mechanism.
            if config.bezbrowser.is_some() {
                page.release().await;
            } else {
                page.close_created().await;
            }
            restored
        })
        .await
        .unwrap_or(false)
    }

    async fn restore_copy(
        &mut self,
        config: &Config,
        key: &str,
        copy: ForeignDraft,
        prior: Option<&str>,
    ) -> bool {
        if self.restore_in_home(config, &copy, prior).await
            && self.drafts.remove_matching_foreign(key, &copy).is_ok()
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
                self.restore_copy(config, key, copy, None).await;
                Ok(())
            }
            Err(_) => {
                self.foreign_warning(key, "chatgpt_foreign_draft_restore_failed");
                Ok(())
            }
        }
    }

    pub(super) async fn finish_foreign(
        &mut self,
        config: &Config,
        key: &str,
        prompt: &str,
        result: &Result<String, BrowserSubmitError>,
    ) {
        let copy = self
            .foreign_copy
            .take()
            .map_or_else(|| self.drafts.load_foreign(key), |copy| Ok(Some(copy)));
        match copy {
            Ok(None) => (),
            Ok(Some(copy)) if restoration_allowed(result) => {
                let prior = (result.is_ok() && copy.matches_prompt(prompt)).then_some(prompt);
                self.restore_copy(config, key, copy, prior).await;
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
                self.restore_copy(config, key, copy, None).await;
            }
            Ok(ForeignRecovery::RestoreConfirmed) => {
                let attempt = self
                    .drafts
                    .get(key)
                    .ok()
                    .and_then(|draft| draft.chatgpt_attempt);
                let prior = attempt
                    .as_ref()
                    .map(|a| a.text.as_str())
                    .filter(|text| copy.matches_prompt(text));
                self.restore_copy(config, key, copy, prior).await;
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
            Ok(Some(copy)) => {
                let prior = prompt.filter(|text| copy.matches_prompt(text));
                self.restore_copy(config, key, copy, prior).await;
            }
            Ok(None) => (),
            Err(_) => self.foreign_warning(key, "chatgpt_foreign_draft_restore_failed"),
        }
    }
}

#[test]
fn restoration_policy_table() {
    use BrowserSubmitError::*;
    for (result, expected) in [
        (Ok("message".into()), true),
        (Err(BeforeSend), true),
        (Err(Refused(Refusal::ForeignDraft)), true),
        (Err(Unknown), false),
    ] {
        assert_eq!(restoration_allowed(&result), expected);
    }
    use ForeignDraftPlan::*;
    for (value, durable, expected) in [
        (
            json!({"status":"save","text":"ёж"}),
            None,
            Save("ёж".into()),
        ),
        (
            json!({"status":"save","text":"ёж"}),
            Some(false),
            ProceedWithWarning("ёж".into()),
        ),
        (json!({"status":"empty"}), None, Empty),
        (
            json!({"status":"ask","reason":"attachments","text":"ёж"}),
            None,
            Ask(Question::Attachments, Some("ёж".into())),
        ),
        (
            json!({"status":"ask","reason":"unreadable"}),
            None,
            Ask(Question::Unreadable, None),
        ),
        (
            json!({"status":"save","text":null}),
            None,
            Ask(Question::Unreadable, None),
        ),
        (Value::Null, None, Ask(Question::Unreadable, None)),
    ] {
        assert_eq!(foreign_draft_plan(&value, durable), expected);
    }
}
