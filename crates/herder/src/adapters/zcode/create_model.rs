//! Pure native model catalog and create-pin verification for `createSession`.
//!
//! `native_catalog` mirrors `readNativeModelCatalog` in `src/adapters/zcode.ts`.
//! `verify_pin` gates an owner-pinned `provider/model$reasoning` against that
//! catalog (through `create_pin::pinned_options`) before any create write, and
//! returns the exact model reference for the create request.

use serde_json::{Value, json};

use crate::adapters::zcode::create::ZcodeCreateTransport;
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

/// Every model with its reasoning levels, from one native registry view.
fn models_with_levels(view: &Value) -> Vec<(String, Vec<String>)> {
    let catalog = native_catalog(view);
    let entries = catalog.pointer("/settings/model/available").and_then(Value::as_array);
    entries
        .into_iter()
        .flatten()
        .zip(listed_models(&catalog))
        .map(|(entry, name)| {
            let levels = entry.pointer("/reasoning/levels").and_then(Value::as_array);
            let levels = levels.into_iter().flatten().filter_map(|level| level["value"].as_str());
            (name, levels.map(str::to_owned).collect())
        })
        .collect()
}

/// Every pin a create accepts: `provider/model$level`.
pub fn pins(view: &Value) -> Vec<String> {
    models_with_levels(view)
        .iter()
        .flat_map(|(name, levels)| levels.iter().map(move |level| format!("{name}${level}")))
        .collect()
}

/// Why a pin was refused, with every model that can be asked for: `provider/model$level|level`.
pub fn unavailable(pin: &str, view: &Value) -> String {
    let known: Vec<String> = models_with_levels(view)
        .iter()
        .map(|(name, levels)| format!("{name}${}", levels.join("|")))
        .collect();
    format!("Модель {pin} недоступна в ZCode. Есть: {}.", known.join(", "))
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

/// The `createSession` arguments with the verified model and its reasoning level.
pub fn pin_args(mut args: Value, model: &Value) -> Value {
    args["model"] = model.clone();
    if let Some(level) = model.pointer("/options/reasoningLevel") {
        args["thoughtLevel"] = level.clone();
    }
    args
}

/// Reads the native model registry once and adds the verified pin to the create
/// arguments. No pin: the arguments pass through unchanged and nothing is read.
pub async fn with_pin<T: ZcodeCreateTransport>(
    transport: &mut T,
    pin: Option<&str>,
    args: Value,
) -> Result<Value, &'static str> {
    let Some(pin) = pin else {
        return Ok(args);
    };
    let view = transport
        .call("model-selection", "getView", json!([]))
        .await
        .map_err(|_| PIN_UNAVAILABLE)?;
    Ok(pin_args(args, &verify_pin(pin, &view)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::zcode::connection::ZcodeConnectionError;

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
    fn pins_name_every_level_of_every_enabled_model() {
        let levels = |values: Value| json!({"optionSpecs": {"reasoningLevel": {"values": values}}});
        let view = json!({"providers": [{"providerId": "p", "models": [
            {"modelId": "a", "config": levels(json!(["low", "high"]))},
            {"modelId": "b", "config": levels(json!([]))},
            {"modelId": "c", "config": {"enabled": false}},
        ]}]});
        assert_eq!(pins(&view), ["p/a$low", "p/a$high"]);
        assert!(pins(&json!({})).is_empty());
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
    fn pinned_model_joins_the_create_args_with_its_reasoning_level() {
        let model = json!({"providerId": "prov", "modelId": "m", "options": {"reasoningLevel": "high"}});
        assert_eq!(
            pin_args(json!({"workspacePath": "/w"}), &model),
            json!({"workspacePath": "/w", "model": model, "thoughtLevel": "high"})
        );
        let plain = json!({"providerId": "prov", "modelId": "m"});
        assert_eq!(
            pin_args(json!({"workspacePath": "/w"}), &plain),
            json!({"workspacePath": "/w", "model": plain})
        );
    }

    /// Serves one registry view and records every native read.
    struct Registry {
        view: Value,
        reads: Vec<String>,
    }

    impl ZcodeCreateTransport for Registry {
        async fn initialize(&mut self, _: &str) -> Result<(), ZcodeConnectionError> {
            Ok(())
        }

        async fn call(
            &mut self,
            service: &str,
            method: &str,
            _: Value,
        ) -> Result<Value, ZcodeConnectionError> {
            self.reads.push(format!("{service}.{method}"));
            Ok(self.view.clone())
        }
    }

    #[tokio::test]
    async fn pin_is_read_once_and_joins_the_create_args_only_when_it_verifies() {
        let mut registry = Registry { view: view(), reads: vec![] };
        let args = with_pin(&mut registry, Some("prov/m$high"), json!({"workspacePath": "/w"}))
            .await
            .unwrap();
        assert_eq!(args["model"]["modelId"], "m");
        assert_eq!(args["thoughtLevel"], "high");
        assert_eq!(registry.reads, vec!["model-selection.getView".to_owned()]);

        let mut registry = Registry { view: view(), reads: vec![] };
        assert_eq!(
            with_pin(&mut registry, Some("prov/m$low"), json!({})).await,
            Err(PIN_UNAVAILABLE)
        );

        let mut registry = Registry { view: view(), reads: vec![] };
        assert_eq!(
            with_pin(&mut registry, None, json!({"a": 1})).await.unwrap(),
            json!({"a": 1})
        );
        assert!(registry.reads.is_empty());
    }

    #[test]
    fn a_refused_pin_names_the_models_that_can_be_asked_for() {
        assert_eq!(
            unavailable("prov/m$low", &view()),
            "Модель prov/m$low недоступна в ZCode. Есть: prov/m$off|high."
        );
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
