//! A send into an open chat needs the page's own copy of the chat (the baseline compares with it). When the
//! page failed to load its data (its query is in error) our own request is not an option, but the page
//! loads the chat itself again when it is reloaded: reload once and ask again, a little later each time.
use super::super::{ChatGptReadError, ChatGptReader};
use crate::adapters::browser::Refusal;
use serde_json::Value;
use std::time::Duration;

/// Pauses before each new look at the baseline after the reload (the page needs a few seconds to load).
const AFTER_RELOAD_MS: [u64; 4] = [1_000, 2_000, 4_000, 8_000];

/// Pure: a baseline refusal worth a reload: an existing chat whose page has no data.
pub(super) fn should_reload(conversation_id: Option<&str>, error: &ChatGptReadError) -> bool {
    conversation_id.is_some() && matches!(error, ChatGptReadError::InvalidResponse)
}

fn first_again() -> ChatGptReadError {
    ChatGptReadError::ComposerPreflight(Refusal::Editor)
}

/// What a refused baseline of an existing chat is worth.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Retry {
    /// The page has no data: reload it and ask again.
    Reload,
    /// The page has not drawn its editor yet (a slow page): look again, the page keeps loading.
    Wait,
    No,
}

/// Pure: the retry of a refused baseline.
pub(super) fn retry_kind(conversation_id: Option<&str>, error: &ChatGptReadError) -> Retry {
    match error {
        _ if should_reload(conversation_id, error) => Retry::Reload,
        ChatGptReadError::ComposerPreflight(Refusal::Editor) if conversation_id.is_some() => Retry::Wait,
        _ => Retry::No,
    }
}

/// What a baseline refused for a missing editor does next, in order: look again (a slow page keeps loading in
/// the same tab; each look waits up to the page script's 20 s), then reload once (a page that failed to open its
/// chat, "Не удалось открыть этот чат", never draws an editor by itself).
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Step {
    Look,
    Reload,
}

pub(super) const EDITOR_PLAN: [Step; 2] = [Step::Look, Step::Reload];

impl ChatGptReader {
    /// A refused baseline, retried as `retry_kind` says; the first error stands when nothing helps.
    pub(super) async fn baseline_retried(&mut self, conversation_id: Option<&str>, args: Value, first: ChatGptReadError) -> Result<Value, ChatGptReadError> {
        let retry = retry_kind(conversation_id, &first);
        if let Some(chat) = conversation_id && super::super::open_again::may_be_unopened(&first) && self.press_open_again(chat, "send").await
            && let Some(value) = self.baseline_after_press(&args).await {
            return Ok(value);
        }
        match retry {
            Retry::Reload => self.baseline_after_reload(args, first).await,
            Retry::Wait => {
                for step in EDITOR_PLAN {
                    let result = match step {
                        Step::Look => self.native("baseline", args.clone()).await,
                        Step::Reload => self.baseline_after_reload(args.clone(), first_again()).await,
                    };
                    match result {
                        Ok(value) => return Ok(value),
                        Err(error) if retry_kind(conversation_id, &error) == Retry::Wait => continue,
                        Err(error) => return Err(error),
                    }
                }
                Err(first)
            }
            Retry::No => Err(first),
        }
    }

    /// Use the same final document guard as a script-version reload; if the composer or its attachments
    /// cannot be observed, retain the original read/baseline refusal instead of destroying a possible draft.
    pub(crate) async fn reload_page(&mut self, why: &'static str) -> bool {
        self.cdp.reload_guarded(why).await
    }

    /// Load the page of `chat` again when it draws no message: with its empty message box, or with none at all.
    pub(crate) async fn reload_empty(&mut self, chat: &str) -> bool {
        use super::super::reload;
        if self.cdp.evaluate(reload::EMPTY_JS).await.ok() != Some(Value::Bool(true)) {
            return false;
        }
        let boxless = format!("{}({})", reload::boxless_reload_js(), Value::from(chat));
        self.reload_page("the page shows no message").await || self.cdp.evaluate(&boxless).await.is_ok_and(|value| value == true)
    }

    /// The baseline once the page has loaded the chat it could not open at first; none when it does not.
    async fn baseline_after_press(&mut self, args: &Value) -> Option<Value> {
        for pause in AFTER_RELOAD_MS {
            tokio::time::sleep(Duration::from_millis(pause)).await;
            match self.native("baseline", args.clone()).await {
                Ok(value) => return Some(value),
                Err(error) if should_reload(Some("chat"), &error) => continue,
                Err(_) => return None,
            }
        }
        None
    }

    /// The baseline again after one reload of the page; the first error stands when it does not help.
    pub(super) async fn baseline_after_reload(&mut self, args: Value, first: ChatGptReadError) -> Result<Value, ChatGptReadError> {
        if !self.cdp.is_bezbrowser() {
            return Err(first);
        }
        if !self.reload_page("baseline after a page without data").await {
            return Err(first);
        }
        // The site may refuse the chat to the page it loads again ("We couldn't open this chat"): such a page is asked
        // once to try again, before the look that would wait 20 s for its editor, or after it when it said so later.
        let chat = args["id"].as_str().unwrap_or_default().to_owned();
        let mut asked = false;
        for pause in AFTER_RELOAD_MS {
            tokio::time::sleep(Duration::from_millis(pause)).await;
            asked = asked || self.press_open_again(&chat, "after a reload").await;
            let error = match self.native("baseline", args.clone()).await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            match after_reload(asked, &error) {
                AfterReload::Look => continue,
                AfterReload::Press if self.press_open_again(&chat, "after a reload").await => {
                    return self.baseline_after_press(&args).await.ok_or(error);
                }
                AfterReload::Press | AfterReload::Refuse => return Err(error),
            }
        }
        Err(first)
    }
}

/// What follows a look at a page we loaded again that gave no baseline.
#[derive(Debug, PartialEq, Eq)]
enum AfterReload {
    /// The page has no data yet: look again.
    Look,
    /// The page may show that it could not open its chat: ask it to try again.
    Press,
    Refuse,
}

/// Pure: the next step after a refused look; a page is asked to try again only once (`asked`).
fn after_reload(asked: bool, error: &ChatGptReadError) -> AfterReload {
    if should_reload(Some("chat"), error) {
        AfterReload::Look
    } else if !asked && super::super::open_again::may_be_unopened(error) {
        AfterReload::Press
    } else {
        AfterReload::Refuse
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_a_page_loaded_again_is_looked_at_again_or_asked_once_or_refused() {
        for (asked, error, expected) in [
            (false, ChatGptReadError::InvalidResponse, AfterReload::Look),
            (true, ChatGptReadError::InvalidResponse, AfterReload::Look),
            (false, ChatGptReadError::ComposerPreflight(Refusal::Editor), AfterReload::Press),
            (true, ChatGptReadError::ComposerPreflight(Refusal::Editor), AfterReload::Refuse),
            (false, ChatGptReadError::ComposerPreflight(Refusal::Draft), AfterReload::Refuse),
            (false, ChatGptReadError::WrongOrigin, AfterReload::Refuse),
        ] {
            assert_eq!(after_reload(asked, &error), expected, "{asked} {error:?}");
        }
    }

    #[test]
    fn a_missing_editor_is_looked_for_again_and_then_the_page_is_reloaded() {
        assert_eq!(EDITOR_PLAN, [Step::Look, Step::Reload]);
    }

    #[test]
    fn table_a_refused_baseline_is_reloaded_waited_for_or_left_alone() {
        for (id, error, expected) in [
            (Some("c"), ChatGptReadError::InvalidResponse, Retry::Reload),
            (Some("c"), ChatGptReadError::ComposerPreflight(Refusal::Editor), Retry::Wait),
            (None, ChatGptReadError::ComposerPreflight(Refusal::Editor), Retry::No),
            (Some("c"), ChatGptReadError::ComposerPreflight(Refusal::Draft), Retry::No),
            (Some("c"), ChatGptReadError::WrongOrigin, Retry::No),
        ] {
            assert_eq!(retry_kind(id, &error), expected, "{id:?} {error:?}");
        }
    }

    #[test]
    fn table_only_an_empty_page_of_an_existing_chat_is_reloaded() {
        for (id, error, expected) in [
            (Some("c"), ChatGptReadError::InvalidResponse, true),
            (None, ChatGptReadError::InvalidResponse, false),
            (Some("c"), ChatGptReadError::WrongOrigin, false),
            (Some("c"), ChatGptReadError::AccountMismatch, false),
            (Some("c"), ChatGptReadError::ProviderStatus(429), false),
        ] {
            assert_eq!(should_reload(id, &error), expected, "{id:?} {error:?}");
        }
    }
}
