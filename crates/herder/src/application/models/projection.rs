//! Fast Agent model-config projection (pure).

use super::types::*;

/// Projection for the Fast Agent adapter's parsed, profile-local configuration.
pub fn fast_agent_config(config: &serde_json::Value) -> Vec<ObservedModel> {
    let mut entries = Vec::new();
    let mut add = |value: &serde_json::Value| {
        if let Some(id) = value.as_str() {
            entries.push(ObservedModel::new(id));
        }
    };
    add(&config["default_model"]);
    if let Some(refs) = config["model_references"].as_object() {
        for (namespace, group) in refs {
            if let Some(fields) = group.as_object() {
                for (name, value) in fields {
                    if namespace != "system" || name != "last_used" {
                        add(value);
                    }
                }
            } else {
                add(group);
            }
        }
    }
    entries
}
