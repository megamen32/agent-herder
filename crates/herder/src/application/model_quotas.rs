//! Account quota snapshots supplied by the quota adapters.
pub use crate::adapters::quota_providers::{model_plan, read_plans, read_provider};
use crate::application::{account_names::{Names, identify}, coordination::limit_board};
use serde_json::Value;

pub async fn read() -> Value {
    let mut result = crate::adapters::quota_providers::read().await;
    if let Some(store) = crate::application::coordination::channel_store::ChannelStore::from_env()
        && let Some(state) = store.root().parent()
    {
        let weeks = crate::application::limit_history::account_names(state);
        name_accounts(&mut result["providers"], &crate::application::account_names::load(state), &weeks);
        let rates = crate::application::limit_rates::stored(state, &result["providers"]);
        result["modelRates"] = Value::Array(rates);
    }
    result
}

/// Every account under the name the site shows for it. No e-mail: any agent may ask.
fn name_accounts(plans: &mut Value, names: &Names, weeks: &[(String, i64)]) {
    for plan in plans.as_array_mut().into_iter().flatten() {
        let provider = plan["provider"].as_str().unwrap_or_default().to_owned();
        for row in plan["accounts"].as_array_mut().into_iter().flatten() {
            let known = limit_board::known_name(&provider, row, weeks);
            row["name"] = serde_json::json!(identify(names, &provider, row, known).name());
        }
    }
}

#[test]
fn accounts_carry_the_names_of_the_site_and_no_mail() {
    let mut plans = serde_json::json!([{"provider":"codex","accounts":[{"backend_id":"key-1","windows":[{"window":"primary_window","limit_window_seconds":604800,"reset_at":700_000}]}]},
        {"provider":"glm","accounts":[{"backend_id":"key-2","name":"big"}]}]);
    let names = Names {
        emails: [("x".to_owned(), [("codex:key-1".to_owned(), "me@mail.example".to_owned())].into())].into(),
        aliases: [("codex:maha".to_owned(), "Маха".to_owned())].into(),
    };
    name_accounts(&mut plans, &names, &[("maha".to_owned(), 700_003)]);
    assert_eq!((&plans[0]["accounts"][0]["name"], &plans[1]["accounts"][0]["name"]), (&serde_json::json!("Маха"), &serde_json::json!("big")));
    assert!(!plans.to_string().contains('@'));
}
