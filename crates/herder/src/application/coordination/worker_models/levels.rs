//! Runtime levels: strength decides the level; available quota decides who goes within it.

use super::{pick, project_route, Place, WorkerModels};
use crate::application::coordination::{channel::Size, model_results::PERCENT_FROM};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DEFAULT_PERCENT: u32 = 10;
const MAX_SCORE: u32 = 10_000; // hundredths of a point on a 0–100 scale

#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize)]
pub struct Quality {
    pub samples: u32,
    pub finished: u32,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct BenchRow {
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    pub size: Size,
    pub quality: Quality,
}

#[derive(Default)]
pub struct Scores {
    pub base: BTreeMap<String, u32>,
    pub efforts: BTreeMap<String, String>,
    pub bench: BTreeMap<(String, Size, Option<String>), Quality>,
}

impl Scores {
    pub fn from_snapshot(base: BTreeMap<String, u32>, bench: Vec<BenchRow>) -> Self {
        Self {
            base,
            efforts: BTreeMap::new(),
            bench: bench
                .into_iter()
                .map(|row| ((row.model, row.size, row.effort), row.quality))
                .collect(),
        }
    }

    fn rating(&self, models: &WorkerModels, name: &str, size: Size) -> Option<Rating> {
        let base = *self.base.get(name)?;
        let model = models.places.get(name)?.model.as_deref()?;
        // Accounts share results only for the same concrete effort, including
        // the unknown bucket. In particular old unknown rows do not rate High.
        let effort = self.efforts.get(name).cloned();
        let quality = pick::every(models, model)
            .into_iter()
            .filter_map(|id| self.bench.get(&(id, size, effort.clone())))
            .fold(Quality::default(), |sum, row| Quality {
                samples: sum.samples.saturating_add(row.samples),
                finished: sum.finished.saturating_add(row.finished),
            });
        Some(adjust(base, quality))
    }
}

#[derive(Clone, Copy, Debug, Serialize)]
pub(super) struct Rating {
    pub(super) base: u32,
    pub(super) score: u32,
    pub(super) samples: u32,
}

/// Keep 20 prior observations at the coding index. From 20 real observations,
/// let the local completion rate correct that index without a hard replacement.
fn adjust(base: u32, quality: Quality) -> Rating {
    if quality.samples < PERCENT_FROM {
        return Rating {
            base,
            score: base,
            samples: 0,
        };
    }
    let prior = u64::from(PERCENT_FROM);
    let count = u64::from(quality.samples) + prior;
    let points = u64::from(base) * prior
        + u64::from(quality.finished.min(quality.samples)) * u64::from(MAX_SCORE);
    Rating {
        base,
        score: ((points + count / 2) / count) as u32,
        samples: quality.samples,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "reason", content = "room", rename_all = "camelCase")]
pub enum Status {
    /// Room behind the mark *after* another item, in thousandths of a point.
    Ready(Option<i64>),
    OwnerReserve(Option<i64>),
    Busy,
    Paced,
    PastMark,
    Exhausted,
}

impl Status {
    fn preference(self) -> Option<(bool, Option<i64>)> {
        match self {
            Self::Ready(room) => Some((true, room)),
            Self::OwnerReserve(room) => Some((false, room)),
            // Past-mark accounts remain a last-resort route when no ready place exists.
            Self::PastMark => Some((false, None)),
            _ => None,
        }
    }
}

/// Use the same projected position as account selection. A short-window guard
/// or occupied slot is checked separately by the caller.
pub fn status(standing: pick::Standing, available: bool, paced: bool) -> Status {
    let (exhausted, reserve, unknown, past, _) = standing;
    if exhausted {
        Status::Exhausted
    } else if !available {
        Status::Busy
    } else if paced {
        Status::Paced
    } else if !unknown && past > 0 {
        Status::PastMark
    } else {
        let room = (!unknown).then_some(past.saturating_neg());
        if reserve {
            Status::OwnerReserve(room)
        } else {
            Status::Ready(room)
        }
    }
}

pub(super) struct Choice {
    pub(super) name: String,
    pub(super) rating: Option<Rating>,
    pub(super) routes: Vec<(Place, Status)>,
}

#[derive(Debug, Serialize)]
pub struct Model {
    pub name: String,
    rating: Option<Rating>,
    status: Status,
}

#[derive(Debug, Serialize)]
pub struct Winner {
    name: String,
    model: Option<String>,
    level: usize,
    status: Status,
}

#[derive(Debug, Serialize)]
pub struct Plan {
    pub percent: u32,
    pub levels: Vec<Vec<Model>>,
    pub winner: Option<Winner>,
    #[serde(skip)]
    pub route: Vec<Place>,
}

/// Unrated and unmetered places keep their configured positions. Assign
/// rated models to the remaining slots by score, then compare to the head of
/// each level, never the previous model. An anchor starts a fresh level.
pub(super) fn choose(percent: u32, choices: Vec<Choice>) -> Plan {
    let percent = percent.min(100);
    let mut rated = Vec::new();
    let slots: Vec<_> = choices
        .into_iter()
        .map(|choice| {
            if choice.rating.is_some() {
                rated.push(choice);
                None
            } else {
                Some(choice)
            }
        })
        .collect();
    rated.sort_by_key(|choice| std::cmp::Reverse(choice.rating.map(|rating| rating.score)));
    let mut rated = rated.into_iter();
    let mut groups: Vec<Vec<Choice>> = Vec::new();
    for choice in slots
        .into_iter()
        .filter_map(|anchor| anchor.or_else(|| rated.next()))
    {
        let head = groups.last().and_then(|group| group[0].rating);
        let together = percent > 0
            && head
                .zip(choice.rating)
                .is_some_and(|(head, here)| here.score * 100 >= head.score * (100 - percent));
        if together {
            if let Some(group) = groups.last_mut() {
                group.push(choice);
            }
        } else {
            groups.push(vec![choice]);
        }
    }
    let mut result = Plan {
        percent,
        levels: Vec::new(),
        winner: None,
        route: Vec::new(),
    };
    let mut fallback = Vec::new();
    for (level, group) in groups.into_iter().enumerate() {
        let mut available = Vec::new();
        let mut description = Vec::new();
        for Choice {
            name,
            rating,
            routes,
        } in group
        {
            let best = routes
                .iter()
                .map(|(_, status)| *status)
                .max_by_key(|status| status.preference())
                .unwrap_or(Status::Busy);
            description.push(Model {
                name,
                rating,
                status: best,
            });
            let index = description.len() - 1;
            available.extend(
                routes.into_iter().filter_map(|(place, status)| {
                    Some((status.preference()?, index, place, status))
                }),
            );
        }
        // Unrated/unmetered singletons still follow the account order already
        // picked for them. Rated levels compare the available accounts together.
        if description
            .first()
            .is_some_and(|model| model.rating.is_some())
        {
            available.sort_by_key(|(room, _, _, _)| std::cmp::Reverse(*room));
        }
        for (_, index, place, status) in available {
            let winner = Winner {
                name: description[index].name.clone(),
                model: place.model.clone(),
                level: level + 1,
                status,
            };
            if status == Status::PastMark {
                fallback.push((place, winner));
            } else {
                append(&mut result, place, winner);
            }
        }
        result.levels.push(description);
    }
    for (place, winner) in fallback {
        append(&mut result, place, winner);
    }
    result
}

fn append(plan: &mut Plan, place: Place, winner: Winner) {
    if !plan.route.contains(&place) {
        plan.winner.get_or_insert(winner);
        plan.route.push(place);
    }
}

/// Materialize only routes allowed by the item/project. The caller supplies
/// the live slot check (the settings page uses the cached quota snapshot).
pub fn plan(
    models: &WorkerModels,
    scores: &Scores,
    topic: &str,
    size: Size,
    names: &[String],
    eligible: impl Fn(&Place) -> bool,
    state: impl Fn(&Place) -> Status,
    metered: impl Fn(&Place) -> bool,
) -> Plan {
    let percent = models
        .projects
        .get(topic)
        .and_then(|project| project.equal_percent)
        .or(models.equal_percent)
        .unwrap_or(DEFAULT_PERCENT)
        .min(100);
    let choices = names
        .iter()
        .filter_map(|name| {
            let mut places = project_route(models, topic, std::slice::from_ref(name));
            places.retain(&eligible);
            if places.is_empty() {
                return None;
            }
            let rating = places
                .iter()
                .any(&metered)
                .then(|| scores.rating(models, name, size))
                .flatten();
            let routes = places
                .into_iter()
                .map(|place| {
                    let status = state(&place);
                    (place, status)
                })
                .collect();
            Some(Choice {
                name: name.clone(),
                rating,
                routes,
            })
        })
        .collect();
    choose(percent, choices)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn enough_completed_work_corrects_index_but_small_samples_do_not() {
        assert_eq!(
            adjust(
                8000,
                Quality {
                    samples: 19,
                    finished: 5
                }
            )
            .score,
            8000
        );
        let corrected = adjust(
            8000,
            Quality {
                samples: 20,
                finished: 10,
            },
        );
        assert_eq!(
            (corrected.score, corrected.base, corrected.samples),
            (6500, 8000, 20)
        );
    }

    #[test]
    fn mark_checks_fail_open_for_unknowns_but_skip_busy_and_exhausted_accounts() {
        assert_eq!(
            status((false, false, false, -1000, 0), true, true),
            Status::Paced
        );
        for (standing, available, wanted) in [
            (
                (false, false, false, -4000, 0),
                true,
                Status::Ready(Some(4000)),
            ),
            ((false, false, false, 1, 0), true, Status::PastMark),
            (
                (false, true, false, -1000, 0),
                true,
                Status::OwnerReserve(Some(1000)),
            ),
            ((false, false, true, 0, 0), true, Status::Ready(None)),
            ((false, false, true, 0, 0), false, Status::Busy),
            ((true, false, false, 0, 0), true, Status::Exhausted),
        ] {
            assert_eq!(status(standing, available, false), wanted);
        }
    }

    #[test]
    fn known_effort_uses_only_matching_results() {
        let models = serde_json::from_value(json!({"places":{"A":{"instance":"oc","model":"a"}}})).unwrap();
        let sample = |effort: Option<&str>, samples, finished| BenchRow {
            model: "a".into(), effort: effort.map(str::to_owned), size: Size::L,
            quality: Quality { samples, finished },
        };
        let mut scores = Scores::from_snapshot([("A".into(), 9000)].into(), vec![
            sample(None, 100, 0), sample(Some("medium"), 100, 0), sample(Some("high"), 20, 20),
        ]);
        scores.efforts.insert("A".into(), "high".into());
        let high = scores.rating(&models, "A", Size::L).unwrap();
        assert_eq!((high.score, high.samples), (9500, 20));
        scores.efforts.insert("A".into(), "max".into());
        let untried = scores.rating(&models, "A", Size::L).unwrap();
        assert_eq!((untried.score, untried.samples), (9000, 0));
    }

    #[test]
    fn project_rules_and_unrated_or_unmetered_anchors_are_preserved() {
        let models = super::super::tidy(serde_json::from_value(json!({
            "equalPercent": 10, "sizes":{"L":["Dot","A","Unknown","B","Off","Denied"]},
            "off":["Off"], "projects":{"p":{"equalPercent":0,"without":["Denied"]}},
            "places":{"Dot":{"members":["dot"]},"A":{"instance":"oc","model":"a"},
                "Unknown":{"instance":"oc","model":"u"},"B":{"instance":"oc","model":"b"},
                "Off":{"instance":"oc","model":"off"},"Denied":{"instance":"oc","model":"denied"}}
        })).unwrap());
        let bench = vec![BenchRow {
            model: "a".into(),
            effort: None,
            size: Size::L,
            quality: Quality {
                samples: 20,
                finished: 20,
            },
        }];
        let scores = Scores::from_snapshot(
            [
                ("A".into(), 9000),
                ("B".into(), 10000),
                ("Dot".into(), 10000),
            ]
            .into(),
            bench,
        );
        let result = plan(
            &models,
            &scores,
            "p",
            Size::L,
            &super::super::for_item(&models, "p", Size::L),
            |_| true,
            |_| Status::Ready(None),
            |place| place.model.is_some(),
        );
        assert_eq!(result.percent, 0);
        assert_eq!(
            result
                .levels
                .iter()
                .map(|level| level[0].name.as_str())
                .collect::<Vec<_>>(),
            ["Dot", "B", "Unknown", "A"]
        );
        assert_eq!(result.levels[3][0].rating.unwrap().score, 9500);
        assert!(result.levels[0][0].rating.is_none() && result.levels[2][0].rating.is_none());
        assert_eq!(result.route[0].members, ["dot"]);
    }
}
