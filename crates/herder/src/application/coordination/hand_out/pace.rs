//! How many items run at once: as many as bring the week of each account to the mark of the time
//! (owner, 30.12.2026). Behind the mark more begin, near it fewer; past it none: the item waits
//! until the mark has moved on (owner, 30.12.2026). What runs counts with its measured share, because the percentages lag behind.

use crate::application::coordination::worker_models::{WorkerModels, lag, pick};
use crate::domain::limit_period;
use serde_json::Value;
use std::collections::BTreeMap;

/// An item begun now spends in the hour ahead, so the mark of then counts.
const AHEAD_S: f64 = 3600.;
/// What an item of a model nobody has measured takes, in percent of a plan of size 1.
const UNMEASURED: f64 = 2.;

#[derive(Clone, Debug, PartialEq)]
struct Share {
    /// Percent of the week an account may still take within the hour; None: nobody knows.
    room: Option<f64>,
    /// Percent of the week one item takes.
    item: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Load {
    items: usize,
    percent: f64,
}

#[derive(Debug, Default)]
pub(super) struct Pace {
    shares: BTreeMap<String, Share>,
    running: BTreeMap<String, Load>,
    /// Items at once on a model that has no limit to follow.
    free: usize,
}

fn share(limit: &Value, units: Option<f64>, now: i64) -> Share {
    let size = limit["weekSize"].as_f64().filter(|size| *size > 0.).unwrap_or(1.);
    // The stretch the mark runs along: shorter while a held reset cuts the week.
    let stretch = limit_period::period(limit["weekReset"].as_i64(), super::super::limit_board::week_period(limit), limit["weekSpendAt"].as_i64(), now)
        .map_or(f64::INFINITY, |p| (p.end - p.start) as f64);
    let week = limit["weekLeft"].is_number().then(|| lag(limit, now)).flatten();
    Share { room: week.map(|behind| behind + 100. * AHEAD_S / stretch), item: units.unwrap_or(UNMEASURED) / size }
}

impl Pace {
    pub fn new(models: &WorkerModels, limits: &Value, now: i64) -> Self {
        let units = |id: &String| Some(limits[id]["itemPercent"].as_f64()? * limits[id]["weekSize"].as_f64()?);
        let known = limits.as_object().into_iter().flatten().filter(|(_, limit)| limit["accounts"].as_object().is_some_and(|rows| !rows.is_empty()));
        let shares = known.map(|(model, limit)| (model.clone(), share(limit, pick::every(models, model).iter().find_map(units), now)));
        Self { shares: shares.collect(), running: BTreeMap::new(), free: models.parallel }
    }

    fn load<'a>(&self, keys: impl Iterator<Item = &'a String>, model: &str) -> Load {
        let load = |key: &str| self.running.get(key).copied().unwrap_or_default();
        keys.map(|key| load(key)).max_by(|a, b| a.percent.total_cmp(&b.percent)).unwrap_or_else(|| load(model))
    }

    /// Share already reserved for running items, in thousandths of a point.
    pub fn reserved<'a>(&self, model: &str, accounts: impl Iterator<Item = &'a String>) -> i64 {
        (self.load(accounts, model).percent * 1000.).round() as i64
    }

    /// Whether the model may begin one more item by the mark.
    pub fn begins<'a>(&self, model: &str, accounts: impl Iterator<Item = &'a String>) -> bool {
        let load = self.load(accounts, model);
        match self.shares.get(model) {
            None => load.items < self.free,
            Some(Share { room: Some(room), .. }) => load.percent < *room,
            Some(Share { room: None, .. }) => load.items == 0,
        }
    }

    pub(super) fn has_mark(&self, model: &str) -> bool {
        self.shares.get(model).is_some_and(|share| share.room.is_some())
    }

    pub fn charge<'a>(&mut self, model: &str, accounts: impl Iterator<Item = &'a String>) {
        let item = self.shares.get(model).map_or(0., |share| share.item);
        let mut keys: Vec<_> = accounts.cloned().collect();
        if keys.is_empty() { keys.push(model.to_owned()); }
        for key in keys {
            let load = self.running.entry(key).or_default();
            *load = Load { items: load.items + 1, percent: load.percent + item };
        }
    }
}

/// Another project comes first every minute, so that a scarce place does not always go to the same one.
pub(in crate::application::coordination) fn fair(mut topics: Vec<String>, now_ms: i64) -> Vec<String> {
    let first = usize::try_from(now_ms / 60_000).unwrap_or(0) % topics.len().max(1);
    topics.rotate_left(first);
    topics
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::limit_period::WEEK_SECONDS;
    use serde_json::json;

    /// Half of the week has passed; an item of `p/a` takes 1 percent.
    fn begun(used: f64, model: &str) -> usize {
        let half = WEEK_SECONDS as i64 / 2;
        let limits = json!({"p/a": {"weekLeft": (100. - used) * 5., "weekSize": 5., "weekReset": half, "itemPercent": 1., "accounts": {"x": {}}},
            "p/dark": {"accounts": {"y": {}}}});
        let mut pace = Pace::new(&WorkerModels { parallel: 3, ..WorkerModels::default() }, &limits, 0);
        assert!(pace.has_mark("p/a"));
        assert!(!pace.has_mark("p/dark"));
        let accounts = |model: &str| limits[model]["accounts"].as_object().map(|rows| rows.keys().cloned().collect::<Vec<_>>()).unwrap_or_default();
        let keys = accounts(model);
        (0..50).take_while(|_| {
            let begins = pace.begins(model, keys.iter());
            if begins { pace.charge(model, keys.iter()); }
            begins
        }).count()
    }

    #[test]
    fn the_further_behind_the_mark_the_more_items_run_at_once() {
        for (used, model, wanted) in [
            (30., "p/a", 21), (45., "p/a", 6), (49.9, "p/a", 1), (52., "p/a", 0),
            (0., "p/dark", 1), (0., "free/model", 3),
        ] {
            assert_eq!(begun(used, model), wanted, "{used} {model}");
        }
    }

    #[test]
    fn a_held_reset_cuts_the_week_so_more_items_begin() {
        // The week began 12 h ago, 23 % used; the provider resets in 6.5 days, a held reset in a day.
        let mut limit = json!({"weekLeft": 77. * 5., "weekSize": 5., "weekReset": 561_600, "itemPercent": 1., "accounts": {"x": {}}});
        let begun = |limit: &Value| {
            let limits = json!({"p/a": limit});
            let mut pace = Pace::new(&WorkerModels::default(), &limits, 0);
            let keys = ["x".to_owned()];
            (0..50).take_while(|_| {
                let begins = pace.begins("p/a", keys.iter());
                if begins { pace.charge("p/a", keys.iter()); }
                begins
            }).count()
        };
        assert_eq!(begun(&limit), 0);
        limit["weekSpendAt"] = json!(86_400);
        // A third of the 1.5 days left is gone, and an hour is a bigger share of them: 14, not 11.
        assert_eq!(begun(&limit), 14);
    }

    #[test]
    fn a_model_nobody_measured_takes_the_cost_of_its_other_account_or_a_guess() {
        let models: WorkerModels = serde_json::from_value(json!({"accounts": {"big": {"p": "b"}, "small": {"p": "s"}},
            "accountPlaces": {"x/small": ["oc/p"]}})).unwrap();
        let limits = json!({"p/a": {"itemPercent": 0.4, "weekSize": 5., "accounts": {"small": {}}},
            "p/big/a": {"weekSize": 20., "accounts": {"big": {}}}, "p/big/new": {"weekSize": 20., "accounts": {"big": {}}}});
        let pace = Pace::new(&models, &limits, 0);
        assert_eq!((pace.shares["p/big/a"].item, pace.shares["p/big/new"].item), (0.1, 0.1));
        assert_eq!(pace.shares["p/a"].item, 0.4);
    }

    #[test]
    fn every_minute_another_project_is_first() {
        let topics = || ["a", "b", "c"].map(str::to_owned).to_vec();
        assert_eq!([0, 60_000, 120_000, 180_000].map(|now| fair(topics(), now)[0].clone()), ["a", "b", "c", "a"]);
        assert!(fair(vec![], 5).is_empty());
    }
}
