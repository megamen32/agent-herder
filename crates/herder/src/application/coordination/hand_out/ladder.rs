//! Which model and effort an item begins with (owner, 30.12.2026). The ladder is a setting: models
//! from the simplest one, each with its efforts from the lowest, every effort a place of its own.
//! Measuring halves: lowest, highest, then the middle on the next item of that size. Items differ,
//! so one result proves nothing: every step keeps its share solved, and results of other steps and
//! sizes count a little.

use crate::application::coordination::{
    channel::{Size, Task},
    model_figures::{self, Kind},
    worker_models::{self, Ladder, WorkerModels, pick},
};
use std::collections::{BTreeMap, BTreeSet};

/// What a result says about a higher or lower step, or another size, against one of its own.
const BORROWED: f64 = 0.3;
const WORKS: f64 = 0.6;
const FAILS: f64 = 0.4;
/// After so many results against its highest effort a model is passed over.
const HOPELESS: f64 = 3.;

/// Results of a model id at a size: solved at the first try, not solved.
pub type Tried = BTreeMap<(String, Size), (u32, u32)>;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Count {
    solved: f64,
    failed: f64,
}

impl Count {
    fn weight(self) -> f64 { self.solved + self.failed }
    fn share(self) -> f64 { (self.solved + 0.5) / (self.weight() + 1.) }
    fn works(self) -> bool { self.weight() > 0. && self.share() >= WORKS }
    fn fails(self) -> bool { self.weight() > 0. && self.share() <= FAILS }
}

/// Native history can spell the default effort explicitly; keep both keys
/// without changing the model identities used by exports or start requests.
fn default_effort_alias(id: &str) -> Option<String> {
    let bare = id.strip_suffix("#default").unwrap_or(id);
    if bare.contains('#') || model_figures::known_effort(bare) {
        return None;
    }
    Some(if bare == id { format!("{bare}#default") } else { bare.to_owned() })
}

fn count(models: &WorkerModels, name: &str, size: Size, kind: Kind) -> Count {
    let Some(model) = models.places.get(name).and_then(|place| place.model.as_deref()) else { return Count::default() };
    let ids: BTreeSet<_> = pick::every(models, model).into_iter()
        .flat_map(|id| default_effort_alias(&id).into_iter().chain([id])).collect();
    let known = models.ladder.as_ref().and_then(|ladder| ladder.known.get(name));
    let logical = pick::unqualified(models, model);
    [Size::S, Size::M, Size::L].into_iter().fold(Count::default(), |mut sum, at| {
        let own: Vec<_> = ids.iter().filter_map(|id| models.tried.get(&(id.clone(), at)).copied())
            .chain(known.and_then(|rows| rows.get(&at).copied())).collect();
        let fallback = own.is_empty().then(|| model_figures::counts(&logical, at, kind)).flatten();
        for (solved, failed) in own.into_iter().chain(fallback) {
            // Solved at a larger size speaks for this one, failed at a smaller one against it.
            sum.solved += f64::from(solved) * if at == size { 1. } else if at > size { BORROWED } else { 0. };
            sum.failed += f64::from(failed) * if at == size { 1. } else if at < size { BORROWED } else { 0. };
        }
        sum
    })
}

/// More effort is taken as not worse, so a step also hears what its neighbours mostly did.
fn heard(own: &[Count]) -> Vec<Count> {
    (0..own.len()).map(|n| Count {
        solved: own[n].solved + BORROWED * own[..n].iter().map(|c| (c.solved - c.failed).max(0.)).sum::<f64>(),
        failed: own[n].failed + BORROWED * own[n + 1..].iter().map(|c| (c.failed - c.solved).max(0.)).sum::<f64>(),
    }).collect()
}

/// The efforts of one model an item goes through, by their number.
fn efforts(own: &[Count], measure: bool) -> Vec<usize> {
    let steps = heard(own);
    let Some(last) = steps.len().checked_sub(1) else { return vec![] };
    let works = steps.iter().position(|step| step.works());
    let mut path = match (works, measure) {
        (None, false) => return vec![],
        (Some(works), false) => vec![works, last],
        (None, true) if steps[last].fails() && steps[last].weight() >= HOPELESS => return vec![],
        (None, true) if steps[0].fails() => vec![last],
        (None, true) => vec![0, last],
        (Some(works), true) => {
            let next = steps[..works].iter().rposition(|step| step.fails()).map_or(0, |fails| fails + 1);
            vec![(next + works) / 2, works, last]
        }
    };
    path.dedup();
    path
}

/// Keep the provider, but ignore the account and a recognized effort suffix.
fn model_key(models: &WorkerModels, name: &str) -> Option<String> {
    let place = models.places.get(name).filter(|place| place.members.is_empty())?;
    let id = pick::unqualified(models, place.model.as_deref()?);
    let model = id.rsplit_once(['-', '#'])
        .filter(|&(_, suffix)| matches!(suffix, "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"))
        .map_or(id.as_str(), |(base, _)| base);
    Some(model.to_owned())
}

/// Measure only models named by the resolved size list. Exact-only mode keeps
/// the existing routes for work already marked with a policy refusal.
pub(super) fn steps_for(models: &WorkerModels, topic: &str, task: &Task, expand: bool) -> Vec<String> {
    let Some((ladder, size)) = models.ladder.as_ref().zip(task.size).filter(|_| !task.urgent) else { return vec![] };
    let eligible = super::names(models, topic, task, size);
    let takes = |name: &str| worker_models::takes_kind(models, topic, task.kind.as_deref(), name);
    let permitted: BTreeSet<_> = if expand && !task.without_gpt {
        eligible.iter().filter(|name| takes(name.as_str())).filter_map(|name| model_key(models, name)).collect()
    } else {
        BTreeSet::new()
    };
    climb(models, ladder, size, task.kind.as_deref().into(), |name| {
        takes(name)
            && models.places.get(name).is_some_and(|place| place.members.is_empty())
            && (eligible.iter().any(|allowed| allowed == name)
                || (!permitted.is_empty() && model_key(models, name).is_some_and(|key| permitted.contains(&key))))
    })
}

/// The names an item of this size goes through, one after the other until it is solved.
fn climb(models: &WorkerModels, ladder: &Ladder, size: Size, kind: Kind, fits: impl Fn(&str) -> bool) -> Vec<String> {
    ladder.models.iter().flat_map(|names| {
        let names: Vec<&String> = names.iter().filter(|name| fits(name)).collect();
        let own: Vec<Count> = names.iter().map(|name| count(models, name, size, kind)).collect();
        efforts(&own, ladder.measure).into_iter().map(|n| names[n].clone()).collect::<Vec<_>>()
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn counts(list: &[(u32, u32)]) -> Vec<Count> {
        list.iter().map(|(solved, failed)| Count { solved: f64::from(*solved), failed: f64::from(*failed) }).collect()
    }

    #[test]
    fn model_figures_route_without_local_history_and_local_counts_override_them() {
        let mut models: WorkerModels = serde_json::from_value(json!({
            "places": {
                "Luna": {"instance":"test","model":"opencodex/gpt-6-luna"},
                "Luna max": {"instance":"test","model":"opencodex/gpt-6-luna-max"}
            },
            "ladder":{"measure":false,"models":[["Luna","Luna max"]]}
        })).unwrap();
        let pick = |models: &WorkerModels| climb(models, models.ladder.as_ref().unwrap(), Size::M, Kind::default(), |_| true);
        assert_eq!(pick(&models), ["Luna", "Luna max"]);
        models.tried.insert(("opencodex/gpt-6-luna#high".into(), Size::M), (0, 20));
        assert_eq!(pick(&models), ["Luna", "Luna max"]);
        models.tried.insert(("opencodex/gpt-6-luna#default".into(), Size::M), (0, 19));
        assert_eq!(pick(&models), ["Luna max"]);
        models.tried.insert(("opencodex/gpt-6-luna".into(), Size::M), (0, 1));
        models.places.get_mut("Luna").unwrap().model = Some("opencodex/gpt-6-luna#default".into());
        assert_eq!(count(&models, "Luna", Size::M, Kind::default()), Count { solved: 0., failed: 20. });
    }

    #[test]
    fn only_default_effort_has_an_implicit_alias() {
        for (id, expected) in [
            ("pool/account/model", Some("pool/account/model#default")),
            ("pool/account/model#default", Some("pool/account/model")),
            ("pool/model#high", None),
            ("pool/model-high", None),
            ("pool/model-high#default", None),
        ] {
            assert_eq!(default_effort_alias(id).as_deref(), expected, "{id}");
        }
    }

    #[test]
    fn size_list_admits_the_models_ladder_path_across_efforts_and_accounts() {
        use super::super::{Slots, startable, steps};
        use crate::application::coordination::channel::fold;

        let mut models: WorkerModels = serde_json::from_value(json!({
            "sizes": {"M": ["GPT Terra"], "L": ["Other"]},
            "accounts": {"alt": {"pool": "alt"}},
            "places": {
                "GPT Terra": {"instance": "i", "model": "pool/alt/terra-low"},
                "GPT Terra low": {"instance": "i", "model": "pool/terra-low"},
                "GPT Terra medium": {"instance": "i", "model": "pool/terra-medium"},
                "GPT Terra high": {"instance": "i", "model": "pool/terra-high"},
                "GPT Terra xhigh": {"instance": "i", "model": "pool/terra-xhigh"},
                "GPT Terra max": {"instance": "i", "model": "pool/terra-max"},
                "Other": {"instance": "i", "model": "pool/other"},
                "Other low": {"instance": "i", "model": "pool/other-low"},
                "Other max": {"instance": "i", "model": "pool/other-max"}
            },
            "projects": {
                "only-other": {"sizes": {"M": ["Other"]}},
                "no-max": {"without": ["Terra max"]}
            },
            "router": {"kinds": {"review": {"without": ["Terra max"]}}},
            "ladder": {"measure": true, "models": [
                ["GPT Terra low", "GPT Terra medium", "GPT Terra high", "GPT Terra xhigh", "GPT Terra max"],
                ["Other low", "Other max"]
            ]}
        })).unwrap();
        let channel = fold(r#"{"type":"task","id":"a","from":"lead","text":"Work","size":"M"}"#);
        let task = &channel.tasks["a"];
        assert_eq!(steps(&models, "p", task), ["GPT Terra low", "GPT Terra max"]);
        assert_eq!(steps(&models, "only-other", task), ["Other low", "Other max"]);
        assert_eq!(steps(&models, "no-max", task), ["GPT Terra low", "GPT Terra xhigh"]);
        let mut judged = task.clone();
        judged.kind = Some("review".into());
        assert_eq!(steps(&models, "p", &judged), ["GPT Terra low", "GPT Terra xhigh"]);
        let mut refused = task.clone();
        refused.without_gpt = true;
        assert!(steps(&models, "p", &refused).is_empty());

        let starts = startable(|_, _, _| Some("/srv/p".into()), &channel, "p", &models, 1, 0, "r", &[], &mut Slots::default());
        let start = &starts[0];
        assert_eq!(start.steps.len(), 2);
        // No additional effort is sent to the existing refusal fallback.
        assert!(start.away.iter().all(|place| matches!(place.model.as_deref(), Some("pool/terra-low" | "pool/alt/terra-low"))));
        assert!(!start.away.is_empty());

        models.ladder.as_mut().unwrap().known = [
            ("GPT Terra low".into(), [(Size::M, (0, 1))].into()),
            ("GPT Terra max".into(), [(Size::M, (1, 0))].into()),
        ].into();
        assert_eq!(steps(&models, "p", task), ["GPT Terra high", "GPT Terra max"]);
    }

    #[test]
    fn measuring_takes_the_lowest_the_highest_and_then_the_middle() {
        let none = (0, 0);
        for (name, own, wanted) in [
            ("new", vec![none; 5], vec![0, 4]),
            ("lowest failed, highest solved", vec![(0, 1), none, none, none, (1, 0)], vec![2, 4]),
            ("the middle failed too", vec![(0, 1), none, (0, 1), none, (2, 0)], vec![3, 4]),
            ("the middle solved", vec![(0, 1), none, (1, 0), none, (1, 0)], vec![1, 2, 4]),
            ("the lowest solves", vec![(2, 0), none, none], vec![0, 2]),
            ("both failed once", vec![(0, 1), none, (0, 1)], vec![2]),
            ("the highest failed often", vec![(0, 1), none, (0, 3)], vec![]),
            ("one effort", vec![none], vec![0]),
        ] {
            assert_eq!(efforts(&counts(&own), true), wanted, "{name}");
        }
        assert_eq!(efforts(&counts(&[none; 5]), false), Vec::<usize>::new(), "not measured: the usual lists");
        assert_eq!(efforts(&counts(&[(0, 3), (1, 1), (5, 1)]), false), [2]);
    }

    /// Items of one size are solved with a chance that grows with the effort.
    #[test]
    fn noisy_halving_finds_the_limit_with_fewer_tries_than_a_climb() {
        let chance = [0.05, 0.1, 0.25, 0.85, 0.95];
        let mut seed = 7_u64;
        let mut solves = |effort: usize| {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            f64::from((seed >> 40) as u32) / f64::from(1_u32 << 24) < chance[effort]
        };
        let (mut own, mut tries, mut climbed) = (vec![Count::default(); 5], 0, 0);
        for _ in 0..40 {
            for effort in efforts(&own, true) {
                tries += 1;
                let solved = solves(effort);
                own[effort] = Count { solved: own[effort].solved + f64::from(solved), failed: own[effort].failed + f64::from(!solved) };
                if solved { break; }
            }
            climbed += (0..5).position(&mut solves).map_or(5, |n| n + 1);
        }
        assert_eq!(heard(&own).iter().position(|step| step.works()), Some(3), "{own:?}");
        assert!(tries * 3 < climbed * 2, "{tries} against {climbed}");
    }

    #[test]
    fn the_climb_goes_on_with_the_next_model_and_counts_both_accounts_and_other_sizes() {
        let mut models: WorkerModels = serde_json::from_value(json!({
            "accounts": {"big": {"p": "b"}}, "accountPlaces": {"x/small": ["i/p"]},
            "places": {"A low": {"instance": "i", "model": "p/a-low"}, "A max": {"instance": "i", "model": "p/a-max"},
                "B low": {"instance": "i", "model": "p/b-low"}, "B max": {"instance": "i", "model": "p/b-max"}},
            "ladder": {"measure": true, "models": [["A low", "A max"], ["B low", "B max"]]}
        })).unwrap();
        let climbs = |models: &WorkerModels, size| climb(models, models.ladder.as_ref().unwrap(), size, Kind::default(), |name| name != "B low");
        assert_eq!(climbs(&models, Size::M), ["A low", "A max", "B max"]);
        models.tried = [(("p/a-max".into(), Size::M), (0, 2)), (("p/big/a-max".into(), Size::M), (0, 1))].into();
        assert_eq!(climbs(&models, Size::M), ["B max"]);
        assert_eq!(climbs(&models, Size::L), ["A max", "B max"], "a smaller size counts, but less");
        models.ladder.as_mut().unwrap().known = [("A max".into(), [(Size::M, (9, 0))].into())].into();
        assert_eq!(climbs(&models, Size::M), ["A low", "A max", "B max"], "results of a bench count as well");
        assert_eq!(climbs(&models, Size::S), ["A low", "A max", "B max"], "a larger one says nothing against it");
    }
}
