//! Send into the conversation of an already open tab. The reader comes from `observe`,
//! which never creates a tab; the guarded submit and its receipt check are the existing
//! `ChatGptReader::submit_guarded`, keyed by the caller's delivery key.
use super::PassiveReader;
use crate::adapters::browser::BrowserSubmitError;

impl PassiveReader {
    /// `request_key` is the delivery key: a repeated call with the same key is answered by the
    /// existing request-key guard, and an ambiguous outcome is reconciled, never resent here.
    pub async fn send_guarded(
        &mut self,
        text: &str,
        request_key: &str,
    ) -> Result<(String, String), BrowserSubmitError> {
        let conversation = self.conversation.clone();
        self.reader
            .submit_guarded(Some(&conversation), text, &[], None, Some(request_key))
            .await
    }
}
