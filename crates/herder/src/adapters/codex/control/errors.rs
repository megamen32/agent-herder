use std::{
    path::PathBuf,
};

use crate::domain::{
    adapter::SubmitError,
};

use crate::adapters::codex::connection::{OpenError, RpcError};

#[derive(Debug)]
pub enum CodexControlOpenError {
    Open(OpenError),
    Rpc(RpcError),
    ProfilePath(std::io::Error),
    ProfileMismatch { expected: PathBuf, observed: String },
    InstanceMismatch,
    InvalidTimeout,
}

impl std::fmt::Display for CodexControlOpenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Open(error) => write!(f, "could not open Codex profile: {error}"),
            Self::Rpc(error) => write!(f, "Codex app-server initialization failed: {error}"),
            Self::ProfilePath(error) => write!(f, "could not resolve Codex profile path: {error}"),
            Self::ProfileMismatch { expected, observed } => write!(
                f,
                "Codex app-server opened a different profile: expected {}, observed {observed}",
                expected.display()
            ),
            Self::InstanceMismatch => {
                f.write_str("Codex process and configured instance identity do not match")
            }
            Self::InvalidTimeout => f.write_str("Codex request timeout must be positive"),
        }
    }
}

impl std::error::Error for CodexControlOpenError {}

impl From<OpenError> for CodexControlOpenError {
    fn from(value: OpenError) -> Self {
        Self::Open(value)
    }
}

impl From<RpcError> for CodexControlOpenError {
    fn from(value: RpcError) -> Self {
        Self::Rpc(value)
    }
}

#[derive(Debug)]
pub enum RequestLookupError {
    Rpc(RpcError),
    InvalidTarget,
    InvalidRequestKey,
    InvalidResponse(String),
    PaginationLimit,
}

impl std::fmt::Display for RequestLookupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Rpc(error) => write!(f, "Codex receipt lookup failed: {error}"),
            Self::InvalidTarget => f.write_str("Codex receipt lookup target is not this instance"),
            Self::InvalidRequestKey => f.write_str("Codex request key is empty or too long"),
            Self::InvalidResponse(reason) => {
                write!(f, "invalid Codex receipt lookup response: {reason}")
            }
            Self::PaginationLimit => {
                f.write_str("Codex receipt lookup did not finish within its page limit")
            }
        }
    }
}

impl std::error::Error for RequestLookupError {}

pub(super) fn definitely_not_sent(error: &RpcError) -> bool {
    matches!(
        error,
        RpcError::NotRunning
            | RpcError::RequestIdExhausted
            | RpcError::Process(_)
            | RpcError::Encode(_)
            | RpcError::Remote {
                code: Some(-32600 | -32601),
                ..
            }
    )
}

pub(super) fn map_rpc_error(error: RpcError) -> SubmitError {
    match error {
        RpcError::NotRunning
        | RpcError::RequestIdExhausted
        | RpcError::Process(_)
        | RpcError::Encode(_) => SubmitError::DefinitelyNotSent {
            reason: error.to_string(),
        },
        // The legacy native adapter treats Codex's invalid-state/parameter
        // response as a server-side pre-admission rejection. Other remote
        // errors remain UNKNOWN because their side-effect semantics are not
        // proven by a transport error alone.
        RpcError::Remote {
            code: Some(-32600), ..
        } => SubmitError::DefinitelyNotSent {
            reason: error.to_string(),
        },
        _ => SubmitError::OutcomeUnknown {
            receipt: None,
            reason: error.to_string(),
        },
    }
}
