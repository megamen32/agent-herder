//! Register existing native sessions without inventing a native-create receipt.
//!
//! The configured adapter observes the exact native route. Registration records
//! addressability and local stop scopes, not native ancestry or caller selfhood.
//! Workspace announcements are metadata in the existing fenced settings table;
//! they never acquire filesystem ownership or release a stop.
use super::{GateError, ScopedAuthority};
use crate::{
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrivateResource},
    domain::address::{InstanceRef, SessionAddress, SessionRef},
};
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
mod listing;
use listing::CreateProof;
pub(crate) use listing::ListingProofs;

pub use crate::mcp::catalog::SessionWorkspace as WorkspaceDeclaration;

const WORKSPACE_KEY: &str = "session.workspace.v1";
const RETAIN_FOREVER: &str = "9999-12-31T23:59:59Z";

pub mod discovery;
pub use discovery::BoundedSessionProbe;

pub const REGISTRATION_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

pub struct RegistrationRequest<'a> {
    pub native_session_id: &'a str,
    /// None preserves an existing announcement. Use update_session_workspace
    /// with None to clear it explicitly.
    pub workspace: Option<&'a WorkspaceDeclaration>,
    pub request_key: &'a str,
    pub now: &'a str,
    pub wait: std::time::Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RegistrationError {
    Unauthorized,
    InvalidInput,
    ProbeUnavailable,
    IdentityMismatch,
    RequestKeyConflict,
    UnverifiedExistingSession,
    Gate(GateError),
    Store,
    Sqlite {
        code: Option<ErrorCode>,
        extended_code: Option<i32>,
        commit_unverified: bool,
    },
}

pub fn utc_now() -> Result<String, RegistrationError> {
    super::mcp_deliver::utc_now().map_err(|_| RegistrationError::InvalidInput)
}

impl From<GateError> for RegistrationError {
    fn from(value: GateError) -> Self {
        Self::Gate(value)
    }
}
impl From<rusqlite::Error> for RegistrationError {
    fn from(error: rusqlite::Error) -> Self {
        Self::sqlite(error, false)
    }
}

impl RegistrationError {
    fn sqlite(error: rusqlite::Error, commit_unverified: bool) -> Self {
        Self::Sqlite {
            code: error.sqlite_error_code(),
            extended_code: error.sqlite_error().map(|error| error.extended_code),
            commit_unverified,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceState {
    pub workspace: Option<WorkspaceDeclaration>,
    pub revision: u64,
    pub updated_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistrationResult {
    pub session_ref: String,
    pub address: SessionAddress,
    pub harness: String,
    pub workspace: Option<WorkspaceDeclaration>,
    pub workspace_revision: u64,
    /// True only when this request first added the immutable route.
    pub registered: bool,
    /// Exact request-key replays return the original result without writes.
    pub replayed: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistrationProof {
    version: u8,
    request_key: String,
    instance: InstanceRef,
    native_session_id: String,
    session_ref: String,
    harness: String,
    authority_generation: String,
    workspace: Option<WorkspaceDeclaration>,
}

mod membership;
mod workspace_paths;
mod records;
mod authority;
#[cfg(test)]
pub(super) mod tests;

pub use membership::*;
pub use workspace_paths::*;
pub use records::*;
