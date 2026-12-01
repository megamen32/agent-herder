use crate::application::models::ObservedModel;
use serde_json::Value;

pub fn configured(config: &Value, pinned: Option<&str>) -> Vec<ObservedModel> {
    let mut rows = pinned
        .into_iter()
        .map(ObservedModel::new)
        .collect::<Vec<_>>();
    if let Some(models) = config["model"].as_object() {
        rows.extend(
            models
                .values()
                .filter_map(Value::as_str)
                .map(ObservedModel::new),
        );
    }
    if let Some(providers) = config["provider"].as_object() {
        for (key, provider) in providers {
            let alias = provider["name"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(key);
            if let Some(models) = provider["models"].as_object() {
                rows.extend(
                    models
                        .keys()
                        .map(|id| ObservedModel::new(&format!("{alias}/{id}"))),
                );
            }
        }
    }
    rows
}
