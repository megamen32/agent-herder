use super::{Error, Panel, Value, json};

// The panel's selectors consume the complete list of IDs.
pub(super) async fn for_panel(panel: &Panel, instance: &str) -> Result<Value, Error> {
    let mut args = json!({"instance_ref":instance,"include_all":true,"limit":100});
    let mut ids = Vec::new();
    loop {
        let mut page = panel.call("discover_models", args.clone()).await?;
        ids.extend(model_ids(&page));
        if page["next_cursor"].is_null() {
            page["models"] = json!(ids);
            return Ok(page);
        }
        let next = page["next_cursor"].as_str().and_then(|cursor| cursor.parse::<usize>().ok());
        let previous = args["cursor"].as_str().and_then(|cursor| cursor.parse::<usize>().ok()).unwrap_or(0);
        if !next.is_some_and(|next| next > previous) {
            return Err(super::error(super::StatusCode::BAD_GATEWAY, "invalid model cursor"));
        }
        args["cursor"] = page["next_cursor"].clone();
    }
}

fn model_ids(page: &Value) -> Vec<String> {
    page["models"].as_array().into_iter().flatten()
        .filter_map(|row| row["id"].as_str().map(str::to_owned)).collect()
}

#[test]
fn selector_ids_preserve_order() {
    assert_eq!(model_ids(&json!({"models":[{"id":"a"},{"id":"b","contextTokens":100}]})), ["a", "b"]);
}
