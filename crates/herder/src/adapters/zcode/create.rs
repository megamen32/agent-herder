//! ZCode native transport seam for one-shot session creation.
//!
//! The narrow trait lets offline tests exercise the create admission boundary
//! without a live supervisor. Decisions live in `create_flow` and the pure
//! `create_*` modules; this file only binds the seam to a real connection.

use std::time::Duration;

use serde_json::{Value, json};

use crate::adapters::zcode::connection::{ZcodeConnection, ZcodeConnectionError};

const CREATE_TIMEOUT: Duration = Duration::from_secs(5);

/// Narrow seam lets offline tests exercise the create admission boundary.
#[allow(async_fn_in_trait)]
pub trait ZcodeCreateTransport {
    async fn initialize(&mut self, workspace: &str) -> Result<(), ZcodeConnectionError>;
    async fn call(
        &mut self,
        service: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, ZcodeConnectionError>;

    /// The single `createSession` write; defaults to the generic call.
    async fn create_session(&mut self, args: Value) -> Result<Value, ZcodeConnectionError> {
        self.call("zcode-agent", "createSession", json!([args]))
            .await
    }
}

impl ZcodeCreateTransport for ZcodeConnection {
    async fn initialize(&mut self, workspace: &str) -> Result<(), ZcodeConnectionError> {
        self.request(
            "zcode-agent",
            "initialize",
            json!([{
                "workspacePath": workspace,
                "workspaceIdentity": workspace,
                "workspaceKey": workspace,
            }]),
            CREATE_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    async fn call(
        &mut self,
        service: &str,
        method: &str,
        params: Value,
    ) -> Result<Value, ZcodeConnectionError> {
        Ok(self
            .request(service, method, params, CREATE_TIMEOUT)
            .await?
            .payload)
    }
}
