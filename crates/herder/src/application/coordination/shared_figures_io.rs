//! I/O boundary for bundled figures and public-catalog identity resolution.
use super::{channel::Size, model_results::Row, shared_figures::{self, Defaults, File},
            worker_models::{self, WorkerModels}};
use crate::adapters::worker_usage::{Routes, catalog_provider};
use serde_json::Value;
use std::{collections::{BTreeMap, BTreeSet}, sync::OnceLock};

fn bundled() -> &'static Defaults {
    static DATA: OnceLock<Defaults> = OnceLock::new();
    DATA.get_or_init(|| {
        let mut files = Vec::new();
        let mut seen = BTreeSet::new();
        for (path, text) in shared_figures::INCLUDED {
            match shared_figures::parse(path, text) {
                Ok(file) if seen.insert((file.provider.clone(), file.model.clone(), file.source.clone())) => files.push(file),
                _ => eprintln!("model figures: invalid or duplicate {path}; continuing without it"),
            }
        }
        shared_figures::combine(&files)
    })
}

/// Keep the caller's place names; only matching public identity/effort gets a default.
fn prepare(models: &WorkerModels, defaults: &Defaults,
           resolve: impl Fn(&str) -> Option<(String, String, String)>) -> BTreeMap<(String, Size), (u32, u32)> {
    let mut out = BTreeMap::new();
    for (name, place) in &models.places {
        let Some(model) = place.model.as_deref() else { continue };
        let Some((provider, model, effort)) = resolve(model) else { continue };
        for size in [Size::S, Size::M, Size::L] {
            if let Some(count) = defaults.get(&(provider.clone(), model.clone(), effort.clone(), size)) {
                out.insert((name.clone(), size), *count);
            }
        }
    }
    out
}

fn identity(models: &WorkerModels, routes: &Routes, id: &str) -> Option<(String, String, String)> {
    let id = worker_models::pick::unqualified(models, id);
    let effort = routes.effort(&id)?;
    let resolved = routes.resolve(&id).1;
    let (provider, model) = resolved.split_once('/')?;
    Some((catalog_provider(provider).to_owned(), model.to_owned(), effort))
}

pub fn for_models(models: &WorkerModels) -> BTreeMap<(String, Size), (u32, u32)> {
    let routes = Routes::read();
    prepare(models, bundled(), |id| identity(models, &routes, id))
}

pub fn for_export(rows: &[Row], models: &WorkerModels, prices: &Value, today: Option<String>) -> Vec<File> {
    let routes = Routes::read();
    shared_figures::export(rows, |id| {
        let (provider, model, effort) = identity(models, &routes, id)?;
        // Names come from the public catalog, not a local model alias. A missing
        // catalog entry or effort is skipped instead of guessing its identity.
        let key = format!("{provider}/{model}");
        prices["models"][key.as_str()]["models_dev"]["model"].as_object()?;
        Some((provider, model, effort))
    }, today, crate::VERSION)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matching_is_by_exact_version_effort_and_place() {
        let models: WorkerModels = serde_json::from_value(json!({"places": {
            "one":{"instance":"x","model":"local/alias"},
            "two":{"instance":"x","model":"local/other"}
        }})).unwrap();
        let defaults = [(("openai".into(), "model-1".into(), "low".into(), Size::M), (8, 2))].into();
        let got = prepare(&models, &defaults, |id| match id {
            "local/alias" => Some(("openai".into(), "model-1".into(), "low".into())),
            "local/other" => Some(("openai".into(), "model-2".into(), "low".into())),
            _ => None,
        });
        assert_eq!(got, [((String::from("one"), Size::M), (8, 2))].into());
    }

    #[test]
    fn identity_removes_account_and_respects_effort() {
        let mut models = WorkerModels::default();
        models.accounts = serde_json::from_value(json!({"side":{"opencodex":"a"}})).unwrap();
        let routes = Routes::with_config(json!({"providers":{"opencodex":{"models":{
            "model-1":{"settings":{"reasoningEffort":"medium"}}
        }}}}));
        assert_eq!(identity(&models, &routes, "opencodex/side/model-1"),
                   Some(("openai".into(), "model-1".into(), "medium".into())));
    }
}
