use super::{archive::Newest, registry::JobRegistry, types::publication_unconfirmed};
use crate::{auth::identity::{Caller, ConnectionIdentity}, mcp::catalog};
use rmcp::model::CallToolResult;

/// How many jobs `job_list` answers. The history is kept for good (14 000 runs
/// after a month), so a caller that names no limit gets the newest ones.
pub(crate) fn listed(limit: Option<u32>) -> usize {
    limit.unwrap_or(100).min(500) as usize
}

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
            catalog::Request::JobList(input) => self
                .newest(Newest::Created, listed(input.limit), |_| true)
                .map(|jobs| serde_json::json!({"jobs":jobs})),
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

#[cfg(test)]
mod tests {
    use super::listed;

    #[test]
    fn a_listing_is_bounded_with_and_without_a_limit() {
        for (limit, expected) in [(None, 100), (Some(0), 0), (Some(7), 7), (Some(9_000), 500)] {
            assert_eq!(listed(limit), expected, "{limit:?}");
        }
    }
}
