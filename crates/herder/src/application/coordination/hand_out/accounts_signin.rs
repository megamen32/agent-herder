//! Authentication pauses follow the declared credential account, or the
//! instance when its account is unknown. A failed or old answer is not proof
//! that the credential works again.
use super::{Refused, REFUSED_MS, WorkerModels};
use crate::workflows::JournalValue;
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::application::coordination) enum Scope {
    Account(String),
    Instance(String),
    LegacyModel(String),
}

impl Scope {
    pub(super) fn of(models: Option<&WorkerModels>, instance: Option<&str>, model: Option<&str>) -> Option<Self> {
        match instance.filter(|id| !id.is_empty()) {
            Some(id) => Some(models.and_then(|m| crate::application::coordination::worker_models::allowed::account(m, id, model))
                .map_or_else(|| Self::Instance(id.into()), Self::Account)),
            None => model.map(|id| Self::LegacyModel(id.into())),
        }
    }

    pub(super) fn name(&self) -> &str {
        match self { Self::Account(id) | Self::Instance(id) | Self::LegacyModel(id) => id }
    }

    pub(in crate::application::coordination) fn nonce_part(&self) -> String {
        match self {
            Self::Account(id) => format!("account:{id}"),
            Self::Instance(id) => format!("instance:{id}"),
            Self::LegacyModel(id) => format!("model:{id}"),
        }
    }

    pub(super) fn holds(&self, models: Option<&WorkerModels>, instance: &str, model: Option<&str>) -> bool {
        match self {
            Self::Instance(id) => id == instance,
            Self::LegacyModel(id) => Some(id.as_str()) == model,
            Self::Account(_) => Self::of(models, Some(instance), model).as_ref() == Some(self),
        }
    }
}

pub(super) fn fault(row: &Value) -> bool {
    row["failure_kind"].as_str().map_or_else(
        || row["last_error"].as_str().is_some_and(workflows_core::provider_error::sign_in_refused),
        |kind| kind == "sign_in",
    )
}

#[derive(Clone)]
pub(super) struct Event {
    at: u64,
    scope: Scope,
    refusal: Option<Refused>,
}

pub(super) fn collect(events: &mut Vec<Event>, run: &Value, models: &WorkerModels) {
    for (key, row) in run["dispatch"].as_object().into_iter().flatten() {
        let model = row["model"].as_str();
        let instance = row["instance"].as_str().filter(|s| !s.is_empty())
            .or_else(|| row["child_instance"].as_str().filter(|s| !s.is_empty()));
        let Some(scope) = Scope::of(Some(models), instance, model) else { continue };
        if fault(row) && let Some(at) = row["failed_at"].as_u64() {
            events.push(Event { at, scope: scope.clone(), refusal: Some(Refused {
                instance: instance.map(str::to_owned), model: model.unwrap_or_default().into(),
                topic: row["hand_out_item"][0].as_str().map(str::to_owned),
                item: row["hand_out_item"][1].as_str().map(str::to_owned),
                since_ms: at, rate: false, auth_scope: Some(scope.clone()),
            }) });
        }
        // Use the time this successful turn was dispatched, not its later
        // reply time. An old answer arriving late does not clear a new fault.
        if let Some(at) = row["dispatched_at"].as_u64()
            && serde_json::from_value::<JournalValue>(run["journal"][key].clone()).is_ok_and(|v| v.is_ok())
        {
            events.push(Event { at, scope, refusal: None });
        }
    }
}

pub(super) fn fold(mut events: Vec<Event>, now_ms: u64) -> Vec<Refused> {
    events.sort_by(|a, b| {
        // At the same millisecond a successful dispatch is not provably later.
        (a.at, a.refusal.is_some(), &a.scope, a.refusal.as_ref().and_then(|r| r.topic.as_deref()), a.refusal.as_ref().and_then(|r| r.item.as_deref()))
            .cmp(&(b.at, b.refusal.is_some(), &b.scope, b.refusal.as_ref().and_then(|r| r.topic.as_deref()), b.refusal.as_ref().and_then(|r| r.item.as_deref())))
    });
    let mut episodes: BTreeMap<Scope, (Refused, u64)> = BTreeMap::new();
    for Event { at, scope, refusal } in events {
        if at > now_ms { continue; }
        match refusal {
            None => { episodes.remove(&scope); }
            Some(refusal) => {
                let episode = episodes.entry(scope).or_insert_with(|| (refusal.clone(), at));
                if at.saturating_sub(episode.1) >= REFUSED_MS { *episode = (refusal, at); }
                else if episode.0.topic.is_none() && refusal.topic.is_some() {
                    episode.0.topic = refusal.topic;
                    episode.0.item = refusal.item;
                }
                episode.1 = at;
            }
        }
    }
    episodes.into_values().filter(|(_, last)| now_ms.saturating_sub(*last) < REFUSED_MS)
        .map(|(first, _)| first).collect()
}
