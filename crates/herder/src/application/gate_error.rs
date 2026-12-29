//! Portable result type of the scoped admission authority, not an authority itself.
#[derive(Debug, PartialEq, Eq)]
pub enum GateError {
    Unavailable,
    Busy,
    Invalid,
    InvalidAttachments(&'static str),
    AttachmentsUnsupported(&'static str),
    SettingsUnsupported(serde_json::Value),
    IdempotencyConflict,
    Store,
}
