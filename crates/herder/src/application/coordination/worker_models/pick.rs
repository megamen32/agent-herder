//! Which account of its provider a start takes. One provider serves several
//! accounts: a plain id (`pool/gpt`) is the usual account, an id with an
//! account's name (`pool/side/gpt`) is that one, the same in every project.

use super::{Place, WorkerModels, allowed};

/// Where a subscription stands, the smaller first: used up, a 5-hour window
/// kept for the owner, unknown figures, and how far use lags behind the mark
/// of the time (thousandths of a point, negative).
pub type Standing = (bool, bool, bool, i64);

const UNKNOWN: Standing = (false, false, true, 0);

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
    models.accounts.get(alias)?.contains_key(provider).then_some(alias)
}

/// The same model on another account, if that account has it under an own id.
fn on(models: &WorkerModels, alias: &str, model: &str) -> Option<String> {
    let (provider, id) = model.split_once('/')?;
    (models.accounts.get(alias)?.contains_key(provider) && plain(models, provider) != Some(alias) && named(models, model).is_none())
        .then(|| format!("{provider}/{alias}/{id}"))
}

/// The other accounts of a model with their ids.
pub fn others<'a>(models: &'a WorkerModels, model: &'a str) -> impl Iterator<Item = (&'a str, String)> + 'a {
    models.accounts.keys().filter_map(move |alias| Some((alias.as_str(), on(models, alias, model)?)))
}

/// The place on every account this project takes: first the one furthest behind
/// its mark, among equals the usual one. The next is there for a used-up limit.
pub(super) fn accounts(models: &WorkerModels, topic: &str, place: &Place) -> Vec<Place> {
    let Some(model) = place.model.as_deref() else {
        return allowed::takes(models, topic, &place.instance, None).then(|| place.clone()).into_iter().collect();
    };
    let mut ids: Vec<_> = std::iter::once(model.to_owned()).chain(others(models, model).map(|(_, id)| id))
        .filter(|id| allowed::takes(models, topic, &place.instance, Some(id)))
        .collect();
    ids.sort_by_key(|id| standing(models, id));
    ids.into_iter().map(|id| Place { model: Some(id), ..place.clone() }).collect()
}

pub(super) fn standing(models: &WorkerModels, model: &str) -> Standing {
    models.standings.get(model).copied().unwrap_or(UNKNOWN)
}

/// Where the place of a name stands in this project, by the account it would take.
pub(super) fn standing_of(models: &WorkerModels, topic: &str, name: &str) -> Standing {
    models.places.get(name).and_then(|place| accounts(models, topic, place).into_iter().next())
        .and_then(|place| Some(standing(models, place.model.as_deref()?))).unwrap_or(UNKNOWN)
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
        for (model, expected) in [("pool/main/g", Some("main")), ("pool/g", None), ("other/main/g", None), ("pool/x/g", None)] {
            assert_eq!(named(&set, model), expected, "{model}");
        }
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

    #[test]
    fn the_account_furthest_behind_its_mark_goes_first() {
        let week = |gone: i64, used: i64| json!({"remainingPercent": 100 - used, "resetAt": 604_800 - gone * 6048, "periodSeconds": 604_800});
        for (main, side, usual) in [
            (week(50, 20), week(50, 40), "pool/main/g"),
            (week(50, 40), week(50, 20), "pool/g"),
            // Both are past the mark: the usual one, however far.
            (week(10, 20), week(10, 60), "pool/g"),
            (week(50, 20), week(10, 20), "pool/main/g"),
            (week(50, 20), json!(null), "pool/main/g"),
            (week(50, 20), json!({"remainingPercent": 0}), "pool/main/g"),
        ] {
            let mut set = models(json!({"exceptAccounts": ["gpt/main"]}));
            set.projects.insert("free".into(), Project::default());
            let set = ranked(set, &json!({"pool/g": side, "pool/main/g": main}), 0);
            assert_eq!(route(&set, "free")[0], usual, "{main} {side}");
            assert_eq!(route(&set, "app")[0], "pool/g", "a rule wins over the limits");
        }
    }
}
