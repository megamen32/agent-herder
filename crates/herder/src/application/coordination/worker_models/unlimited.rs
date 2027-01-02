//! Unlimited quota is a ranking hint, not an exemption from admission rules.

use super::{QuotaCapability, WorkerModels, pick};
use serde_json::{Number, Value};
use std::collections::BTreeMap;

pub(super) type Rank = BTreeMap<String, Option<Number>>;

/// Use the existing coding rating for an explicitly unlimited place, unless
/// the quota snapshot reports a quota for any of the place's model variants.
pub(in crate::application::coordination) fn rank(
    models: &mut WorkerModels,
    limits: &Value,
    score: impl Fn(&str) -> Option<f64>,
) {
    models.unlimited_rank = models
        .model_capabilities
        .iter()
        .filter_map(|(name, caps)| {
            if caps.quota != QuotaCapability::Unlimited {
                return None;
            }
            let place = models.places.get(name)?;
            if place.members.is_empty() {
                let ids = pick::every(models, place.model.as_deref()?);
                // Every measured window contributes a remainingPercent reading.
                // Account metadata alone does not contradict declared unlimited quota.
                if ids.is_empty() || ids.iter().any(|id| limits[id]["remainingPercent"].is_number()) {
                    return None;
                }
            }
            Some((name.clone(), score(name).and_then(Number::from_f64)))
        })
        .collect();
}

pub(in crate::application::coordination) fn is_model(models: &WorkerModels, name: &str) -> bool {
    models.unlimited_rank.contains_key(name)
        && models.places.get(name).is_some_and(|place| place.members.is_empty())
}

/// Keep explicit first offers to mail members. Among remaining fitting places,
/// try unlimited ones by descending score; ties keep the configured order.
pub(in crate::application::coordination) fn prioritize(models: &WorkerModels, names: &mut [String]) {
    let head = names
        .iter()
        .take_while(|name| models.places.get(*name).is_some_and(|place| !place.members.is_empty()))
        .count();
    let key = |name: &String| {
        models.unlimited_rank.get(name).map(|score| {
            score.as_ref().and_then(Number::as_f64).unwrap_or(f64::NEG_INFINITY)
        })
    };
    names[head..].sort_by(|a, b| key(b).partial_cmp(&key(a)).unwrap_or(std::cmp::Ordering::Equal));
}
