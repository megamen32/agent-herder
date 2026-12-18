use super::{registry::JobRegistry, types::publication_unconfirmed};
use crate::{auth::identity::{Caller, ConnectionIdentity}, mcp::catalog};
use rmcp::model::CallToolResult;

impl JobRegistry {
    pub async fn call(
        &self,
        identity: &ConnectionIdentity,
        request: catalog::Request,
    ) -> Option<CallToolResult> {
        if !matches!(identity.caller(), Caller::Principal(_)) {
            return Some(CallToolResult::structured_error(
                serde_json::json!({"code":"unauthorized","effect":"none"}),
            ));
        }
        let result = match request {
            catalog::Request::JobList(input) => self.list().map(|mut jobs| {
                if let Some(limit) = input.limit {
                    jobs.truncate(limit as usize);
                }
                serde_json::json!({"jobs":jobs})
            }),
            catalog::Request::JobGet(input) => self
                .get(&input.job_id)
                .map(|job| serde_json::json!({"job":job})),
            catalog::Request::JobCancel(input) => self
                .cancel(&input.job_id)
                .map(|job| serde_json::json!({"job":job})),
            _ => return None,
        };
        Some(match result {
            Ok(value) => CallToolResult::structured(value),
            Err(error) => CallToolResult::structured_error(
                serde_json::json!({"code":"job_store_unavailable",
                    "effect": if publication_unconfirmed(&error) { "unknown" } else { "none" }}),
            ),
        })
    }
}
