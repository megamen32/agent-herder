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

/// Project only exact pins accepted by the create path, including reasoning levels.
pub fn registry(
    view: &Value,
) -> Result<crate::application::models::CatalogObservation, &'static str> {
    use crate::adapters::zcode::create_model::{pins, verify_pin};
    if !view.get("providers").is_some_and(Value::is_array) {
        return Err("Malformed ZCode registry");
    }
    let rows = pins(view)
        .into_iter()
        .filter(|pin| verify_pin(pin, view).is_ok())
        .map(|pin| ObservedModel::new(&pin))
        .collect();
    Ok(crate::application::models::CatalogObservation {
        rows,
        source: "live".into(),
        warning: None,
    })
}

/// Pure decision: a successful authoritative registry wins, even when it is
/// empty; unavailable or malformed observations permit the warned config fallback.
pub fn decide_registry(
    view: Result<&Value, &'static str>,
) -> Result<crate::application::models::CatalogObservation, &'static str> {
    view.and_then(registry)
}

pub fn fallback(
    reason: &str,
    config: &Value,
    pinned: Option<&str>,
) -> crate::application::models::CatalogObservation {
    crate::application::models::CatalogObservation {
        rows: configured(config, pinned),
        source: "config".into(),
        warning: Some(format!(
            "ZCode registry unavailable: {reason}. Showing configured models; current availability is unverified."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn discovered(
        view: Result<&Value, &'static str>,
        config: &Value,
        pinned: Option<&str>,
    ) -> Result<crate::application::models::CatalogObservation, String> {
        Ok(decide_registry(view).unwrap_or_else(|reason| fallback(reason, config, pinned)))
    }

    #[test]
    fn discovery_uses_only_exact_registry_pins_not_stale_config() {
        let view = json!({"providers":[
            {"providerId":"live","models":[
                {"modelId":"fast","config":{"optionSpecs":{"reasoningLevel":{"values":["off","high"]}}}},
                {"modelId":"disabled","config":{"enabled":false,"optionSpecs":{"reasoningLevel":{"values":["high"]}}}},
                {"modelId":"no-levels","config":{}},
                {"modelId":"ambiguous","config":{"optionSpecs":{"reasoningLevel":{"values":["high","high"]}}}}
            ]}
        ]});
        let config = json!({"model":{"main":"stale/old$medium"}});
        let rows = discovered(Ok(&view), &config, Some("stale/old$medium")).unwrap();
        assert_eq!(rows.source, "live");
        let ids = rows
            .rows
            .iter()
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(ids, ["live/fast$off", "live/fast$high"]);
        assert!(rows.warning.is_none());
        for id in ids {
            assert!(crate::adapters::zcode::create_model::verify_pin(id, &view).is_ok());
        }
    }

    #[test]
    fn fallback_is_warned_and_invalid_shape_is_unavailable_not_live() {
        let config = json!({"model":{"main":"old/model$low"}});
        for view in [Err("Registry timeout"), Ok(&json!({"providers":null}))] {
            let rows = discovered(view, &config, None).unwrap();
            assert_eq!(rows.source, "config");
            assert!(rows.warning.is_some());
            assert_eq!(rows.rows[0].id, "old/model$low");
        }
        let empty = discovered(Ok(&json!({"providers":[]})), &config, None).unwrap();
        assert_eq!(empty.source, "live");
        assert!(
            empty.rows.is_empty(),
            "valid empty registry must not advertise stale config"
        );
    }
}
