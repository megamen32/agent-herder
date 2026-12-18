//! MCP-facing operations over the shared durable workspace ownership library.
//!
//! The offline CLI and this application module use the same resource markers
//! and `owner.json`; this layer adds connection ACL and verified principal
//! checks without introducing another ownership store.
use crate::{
    auth::identity::{Action, Caller, ConnectionIdentity, Grant, PrivateResource},
    domain::{
        address::Authorization,
        resource::{ResourceClaim, ResourceDescriptor, ResourceRef},
    },
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
    ownership::{
        claim::{self, ClaimOutcome},
        manifest::StorageAuthority,
        resource as registry,
    },
};
use rmcp::model::CallToolResult;
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    io,
    time::{SystemTime, UNIX_EPOCH},
};

mod claim_ids;
mod dispatch;
mod errors;
mod guards;
mod operations;
mod types;

#[cfg(test)]
mod tests;

pub use operations::{bind_resource_execution, claim_resource, read_claim, register_resource, release_resource, renew_resource, update_resource};
pub use dispatch::WorkspaceApplication;
pub use types::WorkspaceError;
use claim_ids::*;
use errors::*;
use guards::*;
