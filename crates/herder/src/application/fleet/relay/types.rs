use super::*;

// Not connected to the engine until the managed GPTAdmin route is deployed and proven.
#[allow(dead_code)]
pub(super) struct ManagedDescriptor {
    pub(super) endpoint: Url,
    pub(super) binding: HeaderValue,
}

#[allow(dead_code)]
pub(super) struct ManagedStream {
    pub(super) body: SseBody,
    pub(super) id: u64,
    pub(super) uri: String,
}

pub(super) struct SseBody {
    pub(super) response: reqwest::Response,
    pub(super) buffer: Vec<u8>,
    pub(super) limit: usize,
}
