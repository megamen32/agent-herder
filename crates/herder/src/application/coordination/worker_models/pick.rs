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

/// A distinct OpenCode provider can pin an exact quota identity, not a plan tier.
pub(crate) fn quota_account<'a>(models: &'a WorkerModels, model: &str) -> Option<(&'a str, &'a str)> {
    let (provider, id) = model.split_once('/')?;
    let (alias, _) = id.split_once('/')?;
    let (alias, mappings) = models.account_providers.get_key_value(alias)?;
    let (logical, _) = mappings.iter().find(|(logical, target)| logical != target && target.as_str() == provider)?;
    let key = models.accounts.get(alias)?.get(logical)?;
    key.starts_with("key-").then_some((alias, key))
}

/// The unqualified model is not a fallback when all configured accounts have
/// separate provider keys: that would go back through OpenCode's active login.
fn uses_plain(models: &WorkerModels, model: &str) -> bool {
    let Some((logical, _)) = model.split_once('/') else { return true };
    let mut configured = models.accounts.iter().filter(|(_, map)| map.contains_key(logical)).peekable();
    configured.peek().is_none() || configured.any(|(alias, _)| {
        models.account_providers.get(alias).and_then(|map| map.get(logical)).is_none_or(|target| target == logical)
    })
}

/// The same model on another account, if that account has it under an own id.
fn on(models: &WorkerModels, alias: &str, model: &str) -> Option<String> {
    let (provider, id) = model.split_once('/')?;
    if !models.accounts.get(alias)?.contains_key(provider) || named(models, model).is_some() {
        return None;
    }
    if let Some(target) = models.account_providers.get(alias).and_then(|providers| providers.get(provider))
        && (target != provider || plain(models, provider) != Some(alias))
    {
        return Some(format!("{target}/{alias}/{id}"));
    }
    (plain(models, provider) != Some(alias)).then(|| format!("{provider}/{alias}/{id}"))
}

/// The other accounts of a model with their ids.
pub fn others<'a>(models: &'a WorkerModels, model: &'a str) -> impl Iterator<Item = (&'a str, String)> + 'a {
    models.accounts.keys().filter_map(move |alias| Some((alias.as_str(), on(models, alias, model)?)))
}

/// The logical provider and model id without an explicit account.
pub(in crate::application::coordination) fn unqualified(models: &WorkerModels, model: &str) -> String {
    named(models, model).map_or(model.to_owned(), |alias| {
        let (provider, id) = model.split_once('/').unwrap_or_default();
        let logical = models.account_providers.get(alias)
            .and_then(|map| map.iter().find(|(_, target)| target.as_str() == provider))
            .map_or(provider, |(logical, _)| logical.as_str());
        format!("{logical}/{}", id.split_once('/').unwrap_or_default().1)
    })
}

/// The model on every account, the usual one first, from any of its ids.
pub fn every(models: &WorkerModels, model: &str) -> Vec<String> {
    let usual = unqualified(models, model);
    let others: Vec<_> = others(models, &usual).map(|(_, id)| id).collect();
    uses_plain(models, &usual).then_some(usual).into_iter().chain(others).collect()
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
    fn only_dedicated_routes_participate_and_the_mark_orders_them() {
        let set = tidy(serde_json::from_value(json!({
            "accounts": {"one": {"pool": "key-one"}, "two": {"pool": "key-two"}},
            "accountProviders": {"one": {"pool": "pool-herder-a"}, "two": {"pool": "pool-herder-b"}},
            "places": {"G": {"instance": "oc", "model": "pool/g"}}
        })).unwrap());
        let a = "pool-herder-a/one/g";
        let b = "pool-herder-b/two/g";
        assert_eq!(every(&set, b), [a, b]);
        assert_eq!(quota_account(&set, a), Some(("one", "key-one")));
        assert_eq!(quota_account(&set, "pool/g"), None);
        let limits = json!({(a): week(50, 20., 1., None), (b): week(50, 40., 1., None)});
        let set = ranked(set, &limits, 0, |_, _| None);
        assert_eq!(route(&set, "app"), [a, b]);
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
