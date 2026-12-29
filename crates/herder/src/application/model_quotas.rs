//! Account quota snapshots supplied by the quota adapters.
pub use crate::adapters::quota_providers::{model_plan, read_plans, read_provider};
use serde_json::Value;

pub async fn read() -> Value {
    let mut result = crate::adapters::quota_providers::read().await;
    if let Some(store) = crate::application::coordination::channel_store::ChannelStore::from_env()
        && let Some(state) = store.root().parent()
    {
        result["modelRates"] = Value::Array(crate::application::limit_rates::stored(state));
    }
    result
}
