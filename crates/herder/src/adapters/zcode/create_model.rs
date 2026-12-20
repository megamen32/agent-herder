//! Pure native model catalog and create-pin verification for `createSession`.
//!
//! `native_catalog` mirrors `readNativeModelCatalog` in `src/adapters/zcode.ts`.
//! `verify_pin` gates an owner-pinned `provider/model$reasoning` against that
//! catalog (through `create_pin::pinned_options`) before any create write, and
//! returns the exact model reference for the create request.

use serde_json::{Value, json};

use crate::adapters::zcode::create_pin::{parse_pin, pinned_options};

const PIN_UNAVAILABLE: &str =
    "Pinned ZCode model or reasoning is unavailable in the native catalog";

fn text(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// Enabled provider models with their reasoning values, in the catalog shape `create_pin` reads.
pub fn native_catalog(view: &Value) -> Value {
    let mut available = Vec::new();
    let providers = view
        .get("providers")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();
    for provider in providers {
        let Some(provider_id) = text(provider.get("providerId")) else {
            continue;
        };
        let models = provider
            .get("models")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default();
        for model in models {
            let Some(model_id) = text(model.get("modelId")) else {
                continue;
            };
            if model.pointer("/config/enabled") == Some(&Value::Bool(false)) {
                continue;
            }
            let levels: Vec<Value> = model
                .pointer("/config/optionSpecs/reasoningLevel/values")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|value| json!({"value": value}))
                .collect();
            available.push(json!({
                "ref": {"providerId": provider_id, "modelId": model_id},
                "label": model_id,
                "reasoning": {"levels": levels},
            }));
        }
    }
    json!({"settings": {"model": {"available": available}}})
}

/// `providerId/modelId` for every catalog entry; the pin check accepts either this or the full pin.
pub fn listed_models(catalog: &Value) -> Vec<String> {
    catalog
        .pointer("/settings/model/available")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    let provider = text(entry.pointer("/ref/providerId"))?;
                    let model = text(entry.pointer("/ref/modelId"))?;
                    Some(format!("{provider}/{model}"))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The exact model reference a create request carries for an already parsed pin.
pub fn model_ref(pin: &str) -> Option<Value> {
    let (provider, model, reasoning) = parse_pin(pin)?;
    Some(json!({
        "providerId": provider,
        "modelId": model,
        "options": {"reasoningLevel": reasoning},
    }))
}

/// Verifies the pin against one native registry view and returns the create model reference.
pub fn verify_pin(pin: &str, view: &Value) -> Result<Value, &'static str> {
    let catalog = native_catalog(view);
    let listed = listed_models(&catalog);
    pinned_options(pin, &json!(listed), &catalog, &json!({})).map_err(|_| PIN_UNAVAILABLE)?;
    model_ref(pin).ok_or(PIN_UNAVAILABLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view() -> Value {
        json!({"providers": [
            {"providerId": "prov", "models": [
                {"modelId": "m", "config": {"optionSpecs": {"reasoningLevel": {"values": ["off", "high"]}}}},
                {"modelId": "disabled", "config": {"enabled": false, "optionSpecs": {"reasoningLevel": {"values": ["off"]}}}},
                {"config": {}},
            ]},
            {"providerId": "", "models": [{"modelId": "orphan"}]},
        ]})
    }

    #[test]
    fn native_catalog_keeps_enabled_models_with_string_levels() {
        let catalog = native_catalog(&view());
        assert_eq!(
            catalog,
            json!({"settings": {"model": {"available": [
                {"ref": {"providerId": "prov", "modelId": "m"}, "label": "m",
                 "reasoning": {"levels": [{"value": "off"}, {"value": "high"}]}}
            ]}}})
        );
        assert_eq!(
            native_catalog(&json!({})),
            json!({"settings": {"model": {"available": []}}})
        );
        assert_eq!(listed_models(&catalog), vec!["prov/m".to_owned()]);
    }

    #[test]
    fn verify_pin_accepts_only_exact_listed_model_and_level() {
        let cases = [
            (
                "prov/m$high",
                Ok(
                    json!({"providerId": "prov", "modelId": "m", "options": {"reasoningLevel": "high"}}),
                ),
            ),
            ("prov/m$low", Err(PIN_UNAVAILABLE)),
            ("prov/other$high", Err(PIN_UNAVAILABLE)),
            ("prov/disabled$off", Err(PIN_UNAVAILABLE)),
            ("prov/m", Err(PIN_UNAVAILABLE)),
            ("bad pin", Err(PIN_UNAVAILABLE)),
        ];
        for (pin, expected) in cases {
            assert_eq!(verify_pin(pin, &view()), expected, "{pin}");
        }
        assert_eq!(verify_pin("prov/m$high", &json!({})), Err(PIN_UNAVAILABLE));
    }
}
