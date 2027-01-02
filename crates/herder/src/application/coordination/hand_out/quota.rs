use super::{Channel, GoalState, Place, Slots, Standing, Task, standing};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod workflow;
pub(crate) use workflow::decision as workflow_decision;

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct QuotaRoute {
    pub allowed_route: Vec<Place>,
    pub allowed_away: Vec<Place>,
    pub known_quota: Vec<Reset>,
}

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
pub(super) struct Reset {
    pub place: Place,
    pub until: i64,
}

pub(super) struct Dispatchable {
    pub allowed: Vec<Place>,
    pub route: Vec<Place>,
    pub known: Vec<Reset>,
}

pub(super) fn dispatchable(
    slots: &Slots, allowed: Vec<Place>, task: &Task, planner: bool, now_ms: i64,
) -> Option<Dispatchable> {
    if sleep_due(task).is_some_and(|due| due > now_ms) && !slots.quota_recovered(&allowed, task) {
        return None;
    }
    let known = if planner { vec![] } else { slots.known_quota(&allowed) };
    let candidates: Vec<_> = allowed.iter().filter(|place| !known.iter().any(|reset| &reset.place == *place)).cloned().collect();
    let route = if candidates.is_empty() && !known.is_empty() { vec![] } else { slots.fitting(candidates, task.urgent)? };
    Some(Dispatchable { allowed, route, known })
}

/// Quota accounting can see busy places, but cannot expand the fallback route.
pub(super) fn refusal_places(
    fallback: &[Place], allowed: &[Place], dispatchable: &[Place], is_gpt: impl Fn(&Place) -> bool,
) -> (Vec<Place>, Vec<Place>) {
    let eligible: Vec<_> = fallback.iter().filter(|place| allowed.contains(place) && !is_gpt(place)).cloned().collect();
    let ready = eligible.iter().filter(|place| dispatchable.contains(place)).cloned().collect();
    (eligible, ready)
}

/// All accounts reachable by a place must be exhausted. Within an account,
/// every active blocking window must end; across accounts, the first one suffices.
pub(super) fn reset(limit: &Value, now_ms: i64) -> Option<i64> {
    let accounts = limit["accounts"].as_object()?;
    accounts.values().map(|account| {
        let session = &account["session"];
        [
            (account["weekLeft"].as_f64().is_some_and(|left| left <= 0.), &account["weekReset"]),
            (session["used"].as_f64().is_some_and(|used| used >= 100.), &session["resetAt"]),
        ].into_iter().filter_map(|(full, end)| full.then(|| end.as_i64()?.checked_mul(1000)).flatten())
            .filter(|end| *end > now_ms).max()
    }).try_fold(i64::MAX, |earliest, account| account.map(|at| earliest.min(at)))
        .filter(|_| !accounts.is_empty())
}

pub(in crate::application::coordination) fn sleep_due(task: &Task) -> Option<i64> {
    let due = task.due.as_deref()?;
    let rest = task.goal.note.as_deref()?.strip_prefix("No model had quota until ")?;
    let named_due = rest.split_once(": ")?.0;
    (due == named_due).then(|| super::super::channel::parse_due(due)).flatten()
}

/// A later reading must show room on the place. Cached pre-sleep readings
/// do not override the provider's more recent rejection.
pub(super) fn recovered(limit: &Value, slept_at: i64, now_ms: i64) -> bool {
    limit["accountUnavailable"].is_null() && limit["accounts"].as_object().is_some_and(|accounts| {
        accounts.values().any(|account| {
            let session = &account["session"];
            let fresh = |seen: &Value, reset: &Value| {
                seen.as_i64().is_some_and(|at| at > slept_at && at <= now_ms)
                    && reset.as_i64().and_then(|at| at.checked_mul(1000)).is_some_and(|end| end > now_ms)
            };
            let week = account["weekLeft"].as_f64();
            let short = session["used"].as_f64();
            let active = |end: &Value| end.as_i64().is_some_and(|end| end > now_ms / 1000);
            let blocked = (week.is_some_and(|v| v <= 0.) && active(&account["weekReset"]))
                || (short.is_some_and(|v| v >= 100.) && active(&session["resetAt"]));
            !blocked && ((week.is_some_and(|v| v > 0.) && fresh(&account["weekSeenMs"], &account["weekReset"]))
                || (short.is_some_and(|v| v < 100.) && fresh(&session["seenMs"], &session["resetAt"])))
        })
    })
}

pub(super) fn can_wake(channel: &Channel, task: &Task, now_ms: i64) -> bool {
    if task.goal.state != GoalState::Open || task.assignee.is_some() || task.until.is_some()
        || !sleep_due(task).is_some_and(|due| due > now_ms)
    {
        return false;
    }
    let mut awake = task.clone();
    awake.due = None;
    standing(channel, &awake, now_ms) == Standing::Free
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sleeping_item_is_not_dispatched_without_a_fresh_quota_reading() {
        let due = "2099-01-01T00:00:00Z";
        let channel = super::super::super::channel::fold(&format!(
            "{{\"type\":\"task\",\"id\":\"a\",\"from\":\"herder-hands-r0\",\"text\":\"work\",\"state\":\"open\",\"assignee\":\"\",\"due\":\"{due}\",\"note\":\"No model had quota until {due}: glm\"}}\n"
        ));
        let allowed = vec![serde_json::from_value(json!({"instance": "i", "model": "glm"})).unwrap()];
        let task = &channel.tasks["a"];
        let slots = Slots::default();
        assert!(dispatchable(&slots, allowed.clone(), task, false, 0).is_none());
        let next = dispatchable(&slots, allowed.clone(), task, false, sleep_due(task).unwrap()).unwrap();
        assert_eq!(next.route, allowed);
        assert!(next.known.is_empty());
    }

    #[test]
    fn refusal_quota_route_keeps_busy_fallbacks_but_not_measurements() {
        let place = |model| serde_json::from_value::<Place>(json!({"model":model})).unwrap();
        let (gpt, measure, busy, free, excluded) = (place("gpt"), place("measure"), place("busy"), place("free"), place("excluded"));
        let (eligible, ready) = refusal_places(
            &[excluded, gpt.clone(), busy.clone(), free.clone()],
            &[gpt.clone(), measure.clone(), busy.clone(), free.clone()],
            &[gpt.clone(), measure, free.clone()],
            |place| place == &gpt,
        );
        assert_eq!(eligible, [busy, free.clone()]);
        assert_eq!(ready, [free]);
    }

    #[test]
    fn only_a_fully_exhausted_place_has_a_reset() {
        let a = json!({"weekLeft":0,"weekReset":50,"session":{"used":100,"resetAt":20}});
        let b = json!({"session":{"used":100,"resetAt":30}});
        for (limit, expected) in [
            (json!({}), None),
            (json!({"accounts":{"a":a,"b":b}}), Some(30_000)),
            (json!({"accounts":{"a":a,"b":{"weekLeft":98,"weekReset":55}}}), None),
            (json!({"accounts":{"a":a,"b":{"session":{"used":100,"resetAt":9}}}}), None),
            (json!({"accounts":{"a":{"session":{"used":99,"resetAt":20}}}}), None),
        ] {
            assert_eq!(reset(&limit, 10_000), expected, "{limit}");
        }
    }

    #[test]
    fn only_a_later_observation_with_room_can_wake_a_sleeper() {
        for (seen, left, expected) in [(9_000, 99, false), (12_000, 0, false), (12_000, 99, true)] {
            let limit = json!({"accounts":{"a":{"weekLeft":left,"weekReset":50,"weekSeenMs":seen}}});
            assert_eq!(recovered(&limit, 10_000, 15_000), expected);
        }
    }

    #[test]
    fn a_quota_sleep_can_wake_without_bypassing_other_goals_or_owner_dates() {
        let due = "2027-01-03T02:06:22.000Z";
        let channel = super::super::super::channel::fold(&format!(
            "{{\"type\":\"task\",\"id\":\"a\",\"from\":\"herder-hands-r0\",\"text\":\"work\",\"state\":\"open\",\"assignee\":\"\",\"due\":\"{due}\",\"note\":\"No model had quota until {due}: glm\"}}\n"
        ));
        let task = &channel.tasks["a"];
        assert!(sleep_due(task).is_some());
        assert!(can_wake(&channel, task, 0));
        let rescheduled = Task { due: Some("2099-01-01".into()), ..task.clone() };
        assert!(!can_wake(&channel, &rescheduled, 0));
        let owner = Task { needs_owner: true, ..task.clone() };
        assert!(!can_wake(&channel, &owner, 0));
    }
}
