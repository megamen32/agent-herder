//! How many items run at once: as many as bring the week of each account to the mark of the time
//! (owner, 30.12.2026). Behind the mark more begin, near it fewer; past it none: the item waits
//! until the mark has moved on (owner, 30.12.2026). What runs counts with its measured share, because the percentages lag behind.

use crate::application::coordination::quota_targets::Targets;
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
    units: f64,
    /// A target replaces the aggregate mark only for routes it affects.
    accounts: BTreeMap<String, AccountRoom>,
}

#[derive(Clone, Debug, PartialEq)]
struct AccountRoom {
    room: Option<f64>,
    size: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Load {
    items: usize,
    percent: f64,
    units: f64,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Pace {
    shares: BTreeMap<String, Share>,
    running: BTreeMap<String, Load>,
    /// Items at once on a model that has no limit to follow.
    free: usize,
    by_mark: bool,
}

fn share(limit: &Value, units: Option<f64>, now: i64) -> Share {
    let size = limit["weekSize"].as_f64().filter(|size| *size > 0.).unwrap_or(1.);
    // The stretch the mark runs along: shorter while a held reset cuts the week.
    let stretch = limit_period::period(limit["weekReset"].as_i64(), super::super::limit_board::week_period(limit), limit["weekSpendAt"].as_i64(), now)
        .map_or(f64::INFINITY, |p| (p.end - p.start) as f64);
    let week = limit["weekLeft"].is_number().then(|| lag(limit, now)).flatten();
    let units = units.unwrap_or(UNMEASURED);
    Share { room: week.map(|behind| behind + 100. * AHEAD_S / stretch), item: units / size, units, accounts: BTreeMap::new() }
}

impl Pace {
    #[cfg(test)]
    pub fn new(models: &WorkerModels, limits: &Value, now: i64) -> Self {
        Self::with_targets(models, limits, now, &Targets::default())
    }

    pub fn with_targets(models: &WorkerModels, limits: &Value, now: i64, targets: &Targets) -> Self {
        let units = |id: &String| Some(limits[id]["itemPercent"].as_f64()? * limits[id]["weekSize"].as_f64()?);
        let known = limits.as_object().into_iter().flatten().filter(|(_, limit)| limit["accounts"].as_object().is_some_and(|rows| !rows.is_empty()));
        let shares = known.map(|(model, limit)| {
            let mut share = share(limit, pick::every(models, model).iter().find_map(units), now);
            let provider = crate::application::model_quotas::model_plan(model);
            let accounts = || limit["accounts"].as_object().into_iter().flatten();
            let room_for = |id: &str, row: &Value| targets.room(
                provider, row["quotaTargetId"].as_str().unwrap_or(id), row, now,
            );
            if accounts().any(|(id, row)| room_for(id, row).is_some()) {
                share.accounts = accounts().filter_map(|(id, row)| {
                    let target = room_for(id, row);
                    if target.is_none() && !models.by_mark { return None; }
                    let room = target.or_else(|| {
                        let period = super::super::limit_board::week_period(limit)? as f64;
                        let left = row["weekLeft"].as_f64()?;
                        let stretch = crate::domain::limit_period::period(
                            row["weekReset"].as_i64(), Some(period as u64), None, now,
                        );
                        let behind = crate::domain::limit_period::behind(100. - left, stretch, now)?;
                        Some(behind + 100. * AHEAD_S / period)
                    });
                    let size = row["quotaWeekSize"].as_f64().filter(|s| *s > 0.).unwrap_or(1.);
                    Some((id.clone(), AccountRoom { room, size }))
                }).collect();
            }
            (model.clone(), share)
        });
        Self { shares: shares.collect(), running: BTreeMap::new(), free: models.parallel, by_mark: models.by_mark }
    }

    pub fn has_targets(&self) -> bool {
        self.shares.values().any(|s| !s.accounts.is_empty())
    }

    fn load<'a>(&self, keys: impl Iterator<Item = &'a String>, model: &str) -> Load {
        let load = |key: &str| self.running.get(key).copied().unwrap_or_default();
        keys.map(|key| load(key)).max_by(|a, b| a.percent.total_cmp(&b.percent)).unwrap_or_else(|| load(model))
    }

    /// Whether the model may begin one more item by the mark.
    pub fn begins<'a>(&self, model: &str, accounts: impl Iterator<Item = &'a String>) -> bool {
        let share = self.shares.get(model);
        let route_accounts: Vec<_> = accounts.collect();
        if let Some(share) = share.filter(|s| !s.accounts.is_empty()) {
            let selected: Vec<_> = share.accounts.iter().filter(|(id, _)| route_accounts.iter().any(|route_id| route_id.as_str() == id.as_str())).collect();
            if selected.is_empty() { return true; }
            return selected.into_iter().all(|(id, account)| {
                let load = self.running.get(id).copied().unwrap_or_default();
                account.room.map_or(load.items == 0, |room| load.units / account.size < room)
            });
        }
        if !self.by_mark { return true; }
        let load = self.load(route_accounts.into_iter(), model);
        match share {
            None => load.items < self.free,
            Some(Share { room: Some(room), .. }) => load.percent < *room,
            Some(Share { room: None, .. }) => load.items == 0,
        }
    }

    /// Estimate only the observed aggregate mark. A per-account target may
    /// be reset independently, so its release time is unknown here.
    #[cfg(unix)]
    pub(super) fn explain_at<'a>(&self, model: &str, limit: &Value, accounts: impl Iterator<Item = &'a String>, now: i64) -> (bool, Option<i64>) {
        let Some(current) = self.shares.get(model) else { return (false, None); };
        if !current.accounts.is_empty() { return (true, None); }
        if !self.by_mark || current.room.is_none() { return (false, None); }
        let estimate = (|| {
            let period = limit_period::period(
                limit["weekReset"].as_i64(), super::super::limit_board::week_period(limit),
                limit["weekSpendAt"].as_i64(), now,
            )?;
            let load = self.load(accounts, model).percent;
            let mut lo = now;
            let mut hi = period.end;
            while lo < hi {
                let at = lo + (hi - lo) / 2;
                if share(limit, None, at).room.is_some_and(|room| room > load) { hi = at; }
                else { lo = at + 1; }
            }
            (lo > now).then_some(lo)
        })();
        (true, estimate)
    }

    pub fn charge<'a>(&mut self, model: &str, accounts: impl Iterator<Item = &'a String>) {
        let (item, units) = self.shares.get(model).map_or((0., 0.), |share| (share.item, share.units));
        let mut keys: Vec<_> = accounts.cloned().collect();
        if keys.is_empty() { keys.push(model.to_owned()); }
        for key in keys {
            let load = self.running.entry(key).or_default();
            *load = Load { items: load.items + 1, percent: load.percent + item, units: load.units + units };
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
    fn date_targets_override_only_the_matching_account_and_expire() {
        use super::super::super::quota_targets::{Change, Targets};
        let now = 86_400;
        let end = "1970-01-03T03:00:00+03:00";
        let weeks = json!([{"provider":"codex","backendId":"maha","usedPercent":20,"resetAt":4*now}]);
        let targets = Targets::default().edited(Change::Set {
            provider: "codex".into(), account: Some("maha".into()), date: end.into(), left: 35.,
        }, &weeks, 0).unwrap();
        let model = "opencodex/luna";
        let keys = ["maha-alias".to_owned()];
        let settings = WorkerModels::default();
        for (left, time, reset, wanted) in [
            (57., now, 4*now, false),
            (60., now, 4*now, true),
            (34., now, 4*now, false),
            (34., 2*now, 4*now, true),
        ] {
            let limits = json!({model: {"weekLeft":left, "weekSize":1, "weekReset":reset,
                "accounts":{"maha-alias":{"quotaTargetId":"maha","weekLeft":left,"weekReset":reset}}}});
            let pace = Pace::with_targets(&settings, &limits, time, &targets);
            assert_eq!(pace.begins(model, keys.iter()), wanted, "{left} {time}");
        }
        // Both accounts are behind their own ordinary marks. Only maha is
        // below its date target (57.5% left), so only its route should wait.
        let limits = json!({model: {"weekLeft":60,"weekSize":1,"weekReset":5*now,
            "accounts":{
                "maha-alias":{"quotaTargetId":"maha","weekLeft":57,"weekReset":4*now},
                "pro100":{"weekLeft":60,"weekReset":5*now}
            }}});
        let other_keys = ["pro100".into()];
        let ordinary = Pace::new(&settings, &limits, now);
        assert!(ordinary.begins(model, keys.iter()));
        assert!(ordinary.begins(model, other_keys.iter()));
        let pace = Pace::with_targets(&settings, &limits, now, &targets);
        assert!(!pace.begins(model, keys.iter()));
        assert!(pace.begins(model, other_keys.iter()));
    }

    #[test]
    fn every_minute_another_project_is_first() {
        let topics = || ["a", "b", "c"].map(str::to_owned).to_vec();
        assert_eq!([0, 60_000, 120_000, 180_000].map(|now| fair(topics(), now)[0].clone()), ["a", "b", "c", "a"]);
        assert!(fair(vec![], 5).is_empty());
    }
}
