use super::{CdpCreateError, CdpError, NormalizeError};
use crate::adapters::browser::{BrowserSubmitError, Refusal};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatGptReadError {
    ComposerPreflight(Refusal),
    Cdp(CdpError),
    TargetCreate(CdpCreateError),
    WrongOrigin,
    AccountMismatch,
    ProviderStatus(u16),
    RateLimited(u64),
    /// A required shared profile gate is unavailable before any provider call.
    #[cfg(windows)]
    SharedGateUnavailable,
    InvalidResponse,
    Normalize(NormalizeError),
}

pub(super) fn baseline_error(error: ChatGptReadError) -> BrowserSubmitError {
    BrowserSubmitError::Refused(match error {
        ChatGptReadError::ComposerPreflight(reason) => reason,
        _ => Refusal::Baseline,
    })
}

pub(super) fn regular_chat_url(href: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(href) else {
        return false;
    };
    url.origin().ascii_serialization() == "https://chatgpt.com"
        && url.query().is_none()
        && url.fragment().is_none()
        && (url.path() == "/" || url.path().strip_prefix("/c/").is_some_and(native_id))
}

pub(super) fn native_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

pub(super) fn check_id(id: &str) -> Result<(), ChatGptReadError> {
    super::native::native_id(id)
        .then_some(())
        .ok_or(ChatGptReadError::InvalidResponse)
}

pub(super) fn upload_refusal_is_before_send(release: Option<&Value>) -> bool {
    matches!(release, Some(Value::Bool(_)))
}

#[test]
fn baseline_distinguishes_composer_from_transport() {
    for (error, stage) in [
        (
            ChatGptReadError::ComposerPreflight(Refusal::Draft),
            Refusal::Draft,
        ),
        (ChatGptReadError::Cdp(CdpError::Protocol), Refusal::Baseline),
    ] {
        assert_eq!(baseline_error(error), BrowserSubmitError::Refused(stage));
    }
    assert!(check_id("valid-id").is_ok());
    assert!(check_id("").is_err());
}
