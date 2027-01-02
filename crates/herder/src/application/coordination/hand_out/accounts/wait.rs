//! Read-only explanation from the same account gates as Slots::fitting.
use super::*;
use crate::application::coordination::why_not_running::Kind;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::application::coordination) struct Delay {
    pub kind: Kind,
    pub at: Option<i64>,
}

fn together(guards: &[Delay]) -> Option<Delay> {
    let first = guards.first()?;
    Some(Delay {
        kind: first.kind,
        at: guards.iter().map(|delay| delay.at).collect::<Option<Vec<_>>>()
            .and_then(|dates| dates.into_iter().max()),
    })
}

impl Slots {
    pub(in crate::application::coordination) fn route_delay(&self, route: &[Place], urgent: bool) -> Delay {
        let delay = |place: &Place| {
            if !place.members.is_empty() {
                return Some(Delay { kind: Kind::Places, at: None });
            }
            let name = place.model.as_deref();
            let model = name.unwrap_or(&place.instance);
            let at = &self.limits[name.unwrap_or_default()];
            let mut guards = Vec::new();
            if keys(&self.limits, name).any(|id| self.left.get(id) == Some(&0)) {
                guards.push(Delay { kind: Kind::Places, at: None });
            }
            for id in keys(&self.limits, name) {
                let account = &at["accounts"][id];
                if nearly_used(account, self.now) {
                    let end = account["session"]["resetAt"].as_i64().filter(|end| *end > self.now);
                    guards.push(Delay { kind: Kind::ShortWindow, at: end });
                }
            }
            if !urgent
                && let Some(pace) = &self.pace
                && !pace.begins(model, keys(&self.limits, Some(model)))
            {
                let (marked, ready) = pace.explain_at(model, &self.limits[model], keys(&self.limits, Some(model)), self.now);
                let week = marked && ready.is_some() && self.limits[model]["weekLeft"].as_f64().is_some_and(|left| left <= 0.);
                guards.push(Delay {
                    kind: if week { Kind::Week } else if marked { Kind::TimeMark } else { Kind::Places },
                    at: ready,
                });
            }
            if !at["accountUnavailable"].is_null()
                || self.refused.iter().any(|refusal| refusal.holds(place, &self.limits))
            {
                guards.push(Delay { kind: Kind::Accounts, at: None });
            }
            together(&guards)
        };
        let observed: Vec<_> = route.iter().filter_map(delay).collect();
        if let Some(first) = observed.first()
            && observed.len() == route.len()
        {
            let reported = observed.iter().find(|d| d.kind != Kind::Places).unwrap_or(first);
            return Delay { kind: reported.kind, at: observed.iter().filter_map(|d| d.at).min().map(|s| s.saturating_mul(1000)) };
        }
        Delay { kind: Kind::Accounts, at: None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wait_reason_uses_only_the_actual_route_and_blocking_short_window() {
        let models = WorkerModels { by_mark: false, ..Default::default() };
        let limits = serde_json::json!({
            "allowed": {"accounts": {"one": {"session": {"seenAt": 99, "used": 95, "resetAt": 200}}}},
            "unrelated": {"accounts": {"two": {"session": {"seenAt": 99, "used": 99, "resetAt": 105}}}}
        });
        let slots = Slots::new(&models, limits, 100);
        let route = vec![Place { instance: "fixture".into(), model: Some("allowed".into()), members: vec![] }];
        assert!(slots.fitting(route.clone(), false).is_none());
        assert_eq!(slots.route_delay(&route, false), Delay { kind: Kind::ShortWindow, at: Some(200_000) });
    }

    #[test]
    fn every_gate_must_have_a_known_release() {
        let short = Delay { kind: Kind::ShortWindow, at: Some(130) };
        let mark = Delay { kind: Kind::TimeMark, at: Some(300) };
        assert_eq!(together(&[short, mark]).unwrap().at, Some(300));
        assert_eq!(together(&[short, Delay { kind: Kind::Accounts, at: None }]).unwrap().at, None);
    }
}
