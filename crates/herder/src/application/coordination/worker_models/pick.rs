//! Which account of its provider a start takes. One provider serves several
//! accounts: a plain id (`pool/gpt`) is the usual account, an id with an
//! account's name (`pool/side/gpt`) is that one, the same in every project.

use super::{Place, WorkerModels, allowed};

/// Where a subscription would stand after one more item, the smaller first:
/// used up, a 5-hour window kept for the owner, unknown figures, how far it
/// would be past the mark of the time (thousandths of a point, negative before
/// the mark), and the size of its plan (thousandths, negative).
pub type Standing = (bool, bool, bool, i64, i64);

const UNKNOWN: Standing = (false, false, true, 0, 0);

/// The account that plain ids of this provider use, by its name.
pub fn plain<'a>(models: &'a WorkerModels, provider: &str) -> Option<&'a str> {
    models.account_places.iter()
        .find(|(_, places)| places.iter().any(|place| place.split_once('/').is_some_and(|(_, start)| start == provider)))
        .map(|(account, _)| account.split_once('/').map_or(account.as_str(), |(_, name)| name))
}

/// The account named inside a model id.
pub(super) fn named<'a>(models: &WorkerModels, model: &'a str) -> Option<&'a str> {
    let mut parts = model.splitn(3, '/');
    let (provider, alias, _) = (parts.next()?, parts.next()?, parts.next()?);
    let account = models.accounts.get(alias)?;
    (account.contains_key(provider)
        || models.account_providers.get(alias).is_some_and(|providers| providers.values().any(|id| id == provider)))
        .then_some(alias)
}

/// The same model on another account, if that account has it under an own id.
fn on(models: &WorkerModels, alias: &str, model: &str) -> Option<String> {
    let (provider, id) = model.split_once('/')?;
    if !models.accounts.get(alias)?.contains_key(provider)
        || plain(models, provider) == Some(alias)
        || named(models, model).is_some()
    {
        return None;
    }
    if let Some(target) = models.account_providers.get(alias).and_then(|providers| providers.get(provider)) {
        return Some(format!("{target}/{alias}/{id}"));
    }
    Some(format!("{provider}/{alias}/{id}"))
}

/// The other accounts of a model with their ids.
pub fn others<'a>(models: &'a WorkerModels, model: &'a str) -> impl Iterator<Item = (&'a str, String)> + 'a {
    models.accounts.keys().filter_map(move |alias| Some((alias.as_str(), on(models, alias, model)?)))
}

/// The model on every account, the usual one first, from any of its ids.
pub fn every(models: &WorkerModels, model: &str) -> Vec<String> {
    let usual = named(models, model).map_or(model.to_owned(), |alias| model.replacen(&format!("/{alias}/"), "/", 1));
    let others: Vec<_> = others(models, &usual).map(|(_, id)| id).collect();
    std::iter::once(usual).chain(others).collect()
}

/// The place on every account this project takes: first the one furthest behind
/// its mark after the item, among equals the larger plan. The next is there for a used-up limit.
pub(super) fn accounts(models: &WorkerModels, topic: &str, place: &Place) -> Vec<Place> {
    let Some(model) = place.model.as_deref() else {
        return allowed::takes(models, topic, &place.instance, None).then(|| place.clone()).into_iter().collect();
    };
    let mut ids: Vec<_> = every(models, model).into_iter()
        .filter(|id| allowed::takes(models, topic, &place.instance, Some(id)))
        .collect();
    ids.sort_by_key(|id| standing(models, id));
    ids.into_iter().map(|id| Place { model: Some(id), ..place.clone() }).collect()
}

pub(super) fn standing(models: &WorkerModels, model: &str) -> Standing {
    models.standings.get(model).copied().unwrap_or(UNKNOWN)
}

/// Where the place of a name stands in this project, by the account it would
/// take. All that are past the mark are equal: there the owner's order of the
/// names decides, which accounts do not have.
pub(super) fn standing_of(models: &WorkerModels, topic: &str, name: &str) -> (bool, bool, bool, i64) {
    let (used_up, kept, unknown, past, _) =
    models.places.get(name).and_then(|place| accounts(models, topic, place).into_iter().next())
        .and_then(|place| Some(standing(models, place.model.as_deref()?))).unwrap_or(UNKNOWN);
    (used_up, kept, unknown, past.min(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{Project, project_route, ranked, tidy};
    use serde_json::json;

    fn models(project: serde_json::Value) -> WorkerModels {
        tidy(serde_json::from_value(json!({
            "accounts": {"main": {"pool": "a"}, "side": {"pool": "b"}, "third": {"other": "c"}},
            "accountPlaces": {"gpt/main": ["codex"], "gpt/side": ["oc/pool"]},
            "places": {"G": {"instance": "oc", "model": "pool/g"}, "Z": {"instance": "oc", "model": "zai/z"}},
            "projects": {"app": project},
        })).unwrap())
    }
    fn route(models: &WorkerModels, topic: &str) -> Vec<String> {
        project_route(models, topic, &["G".into(), "Z".into()]).into_iter().filter_map(|place| place.model).collect()
    }

    #[test]
    fn a_plain_id_is_the_usual_account_and_only_the_others_get_a_name() {
        let set = models(json!({}));
        assert_eq!((plain(&set, "pool"), plain(&set, "zai")), (Some("side"), None));
        assert_eq!(others(&set, "pool/g").collect::<Vec<_>>(), [("main", "pool/main/g".to_owned())]);
        assert_eq!(others(&set, "pool/main/g").count() + others(&set, "zai/z").count(), 0);
        for model in ["pool/g", "pool/main/g"] {
            assert_eq!(every(&set, model), ["pool/g", "pool/main/g"], "{model}");
        }
        for (model, expected) in [("pool/main/g", Some("main")), ("pool/g", None), ("other/main/g", None), ("pool/x/g", None)] {
            assert_eq!(named(&set, model), expected, "{model}");
        }
    }

    #[test]
    fn an_account_can_use_its_own_opencode_provider_key() {
        let set = tidy(serde_json::from_value(json!({
            "accounts": {"zai": {"zai-coding-plan": "zai-coding-plan"}, "zhipu": {"zai-coding-plan": "zhipuai-coding-plan"}},
            "accountProviders": {"zai": {"zai-coding-plan": "zai-coding-plan"}, "zhipu": {"zai-coding-plan": "zhipuai-coding-plan"}},
            "accountPlaces": {"glm/zai": ["oc/zai-coding-plan"], "glm/zhipu": ["oc/zai-coding-plan"]},
            "places": {"G": {"instance": "oc", "model": "zai-coding-plan/glm-5.3-flash"}}
        })).unwrap());
        assert_eq!(others(&set, "zai-coding-plan/glm-5.3-flash").collect::<Vec<_>>(),
            [("zhipu", "zhipuai-coding-plan/zhipu/glm-5.3-flash".to_owned())]);
        assert_eq!(named(&set, "zhipuai-coding-plan/zhipu/glm-5.3-flash"), Some("zhipu"));
    }

    #[test]
    fn the_rule_of_a_project_decides_the_account() {
        for (rule, expected) in [
            (json!({}), vec!["pool/g", "pool/main/g", "zai/z"]),
            (json!({"onlyAccounts": ["gpt/main"]}), vec!["pool/main/g", "zai/z"]),
            (json!({"onlyAccounts": ["gpt/side"]}), vec!["pool/g", "zai/z"]),
            (json!({"exceptAccounts": ["gpt/side"]}), vec!["pool/main/g", "zai/z"]),
            (json!({"exceptAccounts": ["gpt/main", "gpt/side"]}), vec!["zai/z"]),
        ] {
            assert_eq!(route(&models(rule.clone()), "app"), expected, "{rule}");
        }
    }

    /// `gone` and `used` in percent of the week, `size` of the plan, `item` the share an item takes of it.
    fn week(gone: i64, used: f64, size: f64, item: Option<f64>) -> serde_json::Value {
        json!({"remainingPercent": 100. - used, "weekLeft": (100. - used) * size, "weekSize": size, "weekPeriodSeconds": 604_800,
            "weekReset": 604_800 - gone * 6048, "itemPercent": item})
    }

    #[test]
    fn the_account_that_ends_up_least_past_its_mark_goes_first() {
        let null = json!(null);
        for (case, main, side, usual) in [
            ("behind", week(50, 20., 1., None), week(50, 40., 1., None), "pool/main/g"),
            ("behind, the other way", week(50, 40., 1., None), week(50, 20., 1., None), "pool/g"),
            ("equal: the item moves the large plan less", week(50, 40., 20., Some(0.25)), week(50, 40., 5., Some(1.)), "pool/main/g"),
            ("equal, the large plan is the usual one", week(50, 40., 5., Some(1.)), week(50, 40., 20., Some(0.25)), "pool/g"),
            ("the cost decides", week(50, 40.5, 20., Some(0.25)), week(50, 40., 5., Some(1.)), "pool/main/g"),
            ("the cost is measured on one account only", week(50, 40.5, 20., None), week(50, 40., 5., Some(1.)), "pool/main/g"),
            ("the small plan is far behind", week(50, 45., 20., Some(0.25)), week(50, 10., 5., Some(1.)), "pool/g"),
            ("both past the mark", week(10, 20., 20., Some(0.25)), week(10, 20., 5., Some(1.)), "pool/main/g"),
            ("both past, the small one less", week(10, 60., 20., Some(0.25)), week(10, 20., 5., Some(1.)), "pool/g"),
            ("no cost known: the larger plan", week(50, 40., 20., None), week(50, 40., 5., None), "pool/main/g"),
            ("one unknown", week(50, 20., 1., None), null.clone(), "pool/main/g"),
            ("one used up", week(50, 20., 1., None), json!({"remainingPercent": 0}), "pool/main/g"),
            ("nothing known: the plan of the settings", null.clone(), null, "pool/main/g"),
        ] {
            let mut set = models(json!({"exceptAccounts": ["gpt/main"]}));
            set.projects.insert("free".into(), Project::default());
            let size = |alias: &str, _: &str| Some(if alias == "main" { 20. } else { 5. });
            let set = ranked(set, &json!({"pool/g": side, "pool/main/g": main}), 0, size);
            assert_eq!(route(&set, "free")[0], usual, "{case}");
            assert_eq!(route(&set, "app")[0], "pool/g", "a rule wins over the limits");
        }
    }
}
