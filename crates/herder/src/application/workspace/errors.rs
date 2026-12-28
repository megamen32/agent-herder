//! Error-to-MCP reply mapping for workspace operations.

use super::*;

pub(super) fn workspace_error(error: WorkspaceError) -> CallToolResult {
    let message = match error {
        WorkspaceError::Unauthorized => "resource write is not authorized".to_owned(),
        WorkspaceError::NotOwner => "claim belongs to another principal".to_owned(),
        WorkspaceError::Ownership(error) => error.to_string(),
    };
    CallToolResult::error(vec![rmcp::model::ContentBlock::text(message)])
}
