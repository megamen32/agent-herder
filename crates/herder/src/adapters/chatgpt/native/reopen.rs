//! Navigate a tab that already served a read to the next conversation. `open_conversation` only works
//! from a fresh blank tab (it needs the home composer); a kept reading tab sits on another `/c/<id>`.
use super::super::{CdpError, ChatGptReadError, ChatGptReader};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{sleep, timeout};

/// The script that moves the page to the conversation (the id was checked: hex and dashes only).
pub(super) fn assign_script(id: &str) -> String {
    format!("(()=>{{location.assign({});return true}})()", json!(super::super::dots::path(id)))
}

impl ChatGptReader {
    /// A tab that is not a blank home any more (it is navigated by `reopen_conversation`, not by the page script).
    pub(crate) fn mark_navigated(&mut self) {
        self.fresh_blank = false;
    }

    /// A tab whose `open_conversation` was refused before it navigated is still a blank tab: allow one more try.
    pub(crate) fn rearm_blank(&mut self) {
        if self.cdp.owns_target() { self.fresh_blank = true; }
    }

    pub async fn reopen_conversation(&mut self, id: &str) -> Result<(), ChatGptReadError> {
        super::super::read_error::check_id(id)?;
        if self.fresh_blank || !self.cdp.owns_target() {
            return Err(ChatGptReadError::InvalidResponse);
        }
        let url = format!("https://chatgpt.com{}", super::super::dots::path(id));
        let before: Option<String> = self.cdp.href().await.ok().and_then(|v| v.as_str().map(str::to_owned));
        if before.as_deref() != Some(url.as_str()) {
            // The navigation can destroy the evaluation context before it is acknowledged.
            match self.cdp.evaluate(&assign_script(id)).await {
                Ok(_) | Err(CdpError::Protocol) => {}
                Err(error) => return Err(ChatGptReadError::Cdp(error)),
            }
        }
        timeout(Duration::from_secs(8), async {
            loop {
                match self.cdp.href().await {
                    Ok(value) if value.as_str() == Some(url.as_str()) => break,
                    Ok(value) if value.as_str().map(str::to_owned) == before => {}
                    Ok(Value::String(_)) | Err(CdpError::Protocol) => {}
                    Ok(_) => return Err(ChatGptReadError::InvalidResponse),
                    Err(error) => return Err(ChatGptReadError::Cdp(error)),
                }
                sleep(Duration::from_millis(100)).await;
            }
            Ok(())
        })
        .await
        .map_err(|_| ChatGptReadError::InvalidResponse)?
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_assigns_only_the_conversation_path() {
        for (id, expected) in [
            ("6b25deb3-6748-83eb-8cb1-70fff65eec18", "(()=>{location.assign(\"/c/6b25deb3-6748-83eb-8cb1-70fff65eec18\");return true})()"),
            ("a", "(()=>{location.assign(\"/c/a\");return true})()"),
        ] {
            assert_eq!(assign_script(id), expected);
        }
    }
}
