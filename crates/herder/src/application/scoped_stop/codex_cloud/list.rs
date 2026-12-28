//! Codex Cloud task listing.

use super::super::codex_cloud_accounts::{self as profiles};
use super::util::*;
use rmcp::model::CallToolResult;
use serde_json::json;

pub(in crate::application::scoped_stop) async fn list() -> CallToolResult {
    let Some(accounts) = profiles::accounts() else {
        return error("invalid_cloud_accounts_registry", "none");
    };
    let rows = futures_util::future::join_all(accounts.into_iter().map(|account| async move {
        let inventory = profiles::discover(&account.codex_home, None).await;
        json!({"name":account.name,"accountIdPrefix":inventory.account_id_prefix,"environmentCount":inventory.count})
    })).await;
    CallToolResult::structured(json!({"accounts":rows}))
}
