//! Workspace error and grant-based write guards.

use super::*;

#[derive(Debug)]
pub enum WorkspaceError {
    Unauthorized,
    NotOwner,
    Ownership(io::Error),
}
