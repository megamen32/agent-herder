use super::*;
use crate::adapters::browser::{
    Refusal,
    drafts::foreign::{ForeignDraft, ForeignRecovery},
};
use std::cell::Cell;

pub(super) const RESTORE_BUDGET: Duration = Duration::from_secs(8);

fn restoration_allowed(result: &Result<String, BrowserSubmitError>) -> bool {
    matches!(
        result,
        Ok(_) | Err(BrowserSubmitError::BeforeSend | BrowserSubmitError::Refused(_))
    )
}

fn capture_text(value: &Value) -> Result<String, BrowserSubmitError> {
    use BrowserSubmitError::Refused;
    match value["status"].as_str() {
        Some("attachments") => Err(Refused(Refusal::ForeignDraftAttachments)),
        Some("save") => value["text"]
            .as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128 * 1024)
            .map(str::to_owned)
            .ok_or(Refused(Refusal::ForeignDraft)),
        _ => Err(Refused(Refusal::ForeignDraft)),
    }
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
    key: &str,
    prompt: &str,
    active: &mut Option<ForeignDraft>,
) -> Result<(), BrowserSubmitError> {
    use BrowserSubmitError::Refused;
    let value = operation(page, "capture", None, None)
        .await
        .ok_or(Refused(Refusal::ForeignDraft))?;
    let text = capture_text(&value)?;
    let copy = active.insert(
        drafts
            .save_foreign(key, text, prompt)
            .map_err(|_| Refused(Refusal::ForeignDraft))?,
    );
    let cleared = operation(page, "clear", Some(&copy.text), None).await;
    if cleared
        .as_ref()
        .is_some_and(|value| value["status"] == "cleared")
    {
        Ok(())
    } else if cleared
        .as_ref()
        .is_some_and(|value| value["status"] == "attachments")
    {
        Err(Refused(Refusal::ForeignDraftAttachments))
    } else {
        Err(Refused(Refusal::ForeignDraft))
    }
}

pub(super) struct FirstSend<'a> {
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
) -> Result<(String, String), BrowserSubmitError> {
    use BrowserSubmitError::{BeforeSend, Refused, Unknown};
    let FirstSend {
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
        if result == Err(Refused(Refusal::ForeignDraft)) && !armed.get() {
            save_and_clear(page, drafts, key, text, active).await?;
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
    if restored && drafts.remove_foreign(key).is_ok() {
        ForeignRefusal::Restored
    } else {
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

    pub(super) fn foreign_warning(&mut self, key: &str, code: &str) {
        let path = self.drafts.foreign_path(key).ok();
        let warning = json!({"code":code, "path":path});
        // The outer AHAP consumer may not expose optional warning fields.
        // Emit the same metadata on stderr, never the draft itself.
        eprintln!("{warning}");
        self.foreign_warning = Some(warning);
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
            && self.drafts.remove_foreign(key).is_ok()
        {
            true
        } else {
            self.foreign_warning(key, "chatgpt_foreign_draft_restore_failed");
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
                if self.restore_copy(config, key, copy, None).await {
                    Ok(())
                } else {
                    Err(BrowserSubmitError::Refused(Refusal::ForeignDraft))
                }
            }
            Err(_) => {
                self.foreign_warning(key, "chatgpt_foreign_draft_restore_failed");
                Err(BrowserSubmitError::Refused(Refusal::ForeignDraft))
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
        if self.foreign_warning.is_some() {
            return;
        }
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
            Ok(Some(_)) => self.foreign_warning(key, "chatgpt_foreign_draft_restore_pending"),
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
    for (value, expected) in [
        (json!({"status":"save","text":"ёж\n—"}), Ok("ёж\n—".into())),
        (
            json!({"status":"save","text":""}),
            Err(Refused(Refusal::ForeignDraft)),
        ),
        (
            json!({"status":"save","text":null}),
            Err(Refused(Refusal::ForeignDraft)),
        ),
        (
            json!({"status":"attachments"}),
            Err(Refused(Refusal::ForeignDraftAttachments)),
        ),
        (
            json!({"status":"refuse"}),
            Err(Refused(Refusal::ForeignDraft)),
        ),
    ] {
        assert_eq!(capture_text(&value), expected);
    }
}
