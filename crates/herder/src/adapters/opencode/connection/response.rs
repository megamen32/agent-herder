use super::*;

impl OpenCodeResponse {
    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub fn status(&self) -> StatusCode {
        self.response.status()
    }

    pub async fn bytes(self) -> Result<Vec<u8>, OpenCodeRequestError> {
        self.response
            .bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|_| OpenCodeRequestError {
                request_id: self.request_id,
                failure: OpenCodeRequestFailure::OutcomeUnknown,
            })
    }

    pub async fn json<T: DeserializeOwned>(self) -> Result<T, OpenCodeRequestError> {
        let request_id = self.request_id;
        self.response
            .json()
            .await
            .map_err(|_| OpenCodeRequestError {
                request_id,
                failure: OpenCodeRequestFailure::OutcomeUnknown,
            })
    }

    /// Optional reads can impose a strict response-body ceiling while streaming.
    pub(crate) async fn bounded_bytes(mut self, limit: usize) -> Option<Vec<u8>> {
        if self.response.content_length().is_some_and(|size| size > limit as u64) {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = self.response.chunk().await.ok()? {
            if chunk.len() > limit.saturating_sub(bytes.len()) { return None; }
            bytes.extend_from_slice(&chunk);
        }
        Some(bytes)
    }
}
