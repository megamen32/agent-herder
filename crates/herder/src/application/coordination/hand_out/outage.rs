use super::{Letter, Place};
use crate::workflows::owner_outage::{Outages, PAUSE_MS};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub(in crate::application::coordination) struct Resting<'a> {
    instance: &'a str,
    model: Option<&'a str>,
    reason: &'a str,
    until_ms: u64,
}

impl Outages {
    pub(super) fn resting<'a>(&'a self, place: &'a Place, now_ms: u64) -> Option<Resting<'a>> {
        let episode = self.0.get(&place.instance)?;
        let until_ms = episode.last.at.saturating_add(PAUSE_MS);
        (place.members.is_empty() && now_ms < until_ms).then_some(Resting {
            instance: &place.instance,
            model: place.model.as_deref(),
            reason: episode.last.reason.as_deref()?,
            until_ms,
        })
    }

    pub(super) fn letters(&self) -> impl Iterator<Item = Letter> + '_ {
        self.0.values().map(|episode| {
            let first = &episode.first;
            Letter {
                topic: first.topic.clone(),
                me: "herder-hands-owner-outage".into(),
                to: vec![super::super::channel::address::COORDINATOR.into()],
                text: format!(
                    "{}: adapter unavailable at startup ({}); no task was sent to it for {}. Its places are resting; hand-out will try other allowed places and retry this instance later.",
                    first.instance, first.reason.as_deref().unwrap_or_default(), first.item),
                nonce: format!("owner-outage-{}", super::super::channel::line_id(&format!("{}|{}", first.instance, first.at))),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use crate::workflows::owner_outage::Observation;

    #[test]
    fn one_letter_per_episode_and_every_model_rests_until_the_probe() {
        let event = |at, reason: Option<&str>, topic: &str| Observation {
            instance: "worker".into(), at, reason: reason.map(str::to_owned), topic: topic.into(), item: "one".into(),
        };
        let place: Place = serde_json::from_value(json!({"instance":"worker","model":"other/model"})).unwrap();
        let other: Place = serde_json::from_value(json!({"instance":"other","model":"other/model"})).unwrap();
        let first = event(100, Some("offline"), "first");
        let later = event(200, Some("still offline"), "second");
        let mut episodes = Outages::default();
        episodes.observe(first);
        episodes.observe(later);
        let letter = episodes.letters().next().unwrap();
        assert_eq!(letter.topic, "first");
        assert_eq!(episodes.letters().count(), 1);
        assert!(episodes.resting(&place, 200 + PAUSE_MS - 1).is_some());
        assert!(episodes.resting(&place, 200 + PAUSE_MS).is_none());
        assert!(episodes.resting(&other, 200).is_none());
        let recovered = event(300, None, "second");
        assert!(episodes.observe(recovered));
        assert_eq!(episodes.letters().count(), 0);
        episodes.observe(event(400, Some("offline"), "second"));
        assert_ne!(episodes.letters().next().unwrap().nonce, letter.nonce);
    }
}
