//! A send into an open chat needs the page's own copy of the chat (the baseline compares with it). When the
//! page failed to load its data (its query is in error) our own request is not an option, but the page
//! loads the chat itself again when it is reloaded: reload once and ask again, a little later each time.
use super::super::{ChatGptReadError, ChatGptReader};
use serde_json::Value;
use std::time::Duration;

/// Pauses before each new look at the baseline after the reload (the page needs a few seconds to load).
const AFTER_RELOAD_MS: [u64; 4] = [1_000, 2_000, 4_000, 8_000];

/// Pure: a baseline refusal worth a reload: an existing chat whose page has no data.
pub(super) fn should_reload(conversation_id: Option<&str>, error: &ChatGptReadError) -> bool {
    conversation_id.is_some() && matches!(error, ChatGptReadError::InvalidResponse)
}

impl ChatGptReader {
    /// The baseline again after one reload of the page; the first error stands when it does not help.
    pub(super) async fn baseline_after_reload(&mut self, args: Value, first: ChatGptReadError) -> Result<Value, ChatGptReadError> {
        if !self.cdp.is_bezbrowser() {
            return Err(first);
        }
        // The reload destroys the evaluation context; an error here is expected and says nothing.
        let _ = self.cdp.evaluate("(()=>{setTimeout(()=>location.reload(),0);return true})()").await;
        for pause in AFTER_RELOAD_MS {
            tokio::time::sleep(Duration::from_millis(pause)).await;
            match self.native("baseline", args.clone()).await {
                Ok(value) => return Ok(value),
                Err(error) if should_reload(Some("chat"), &error) => continue,
                Err(error) => return Err(error),
            }
        }
        Err(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
