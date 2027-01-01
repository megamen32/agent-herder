//! Pure scheduling decisions for workflow automations (cron and webhook triggers).
//! Cron parsing is a host port: callers pass `next_fire`.

use crate::digest::digest;
use crate::store_model::{WorkflowAutomation, WorkflowDefinition, WorkflowFile, WorkflowTrigger};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io;

#[derive(Debug, PartialEq, Eq)]
pub struct AutomationScheduleDecision {
    pub enabled: bool,
    pub next_fire_at_ms: Option<u64>,
    pub diagnostic: Option<String>,
}

pub fn automation_schedule_decision(
    enabled: bool,
    has_webhook: bool,
    previous_diagnostic: Option<&str>,
    next_fire: Result<Option<u64>, String>,
) -> Result<AutomationScheduleDecision, String> {
    if !enabled {
        return Ok(AutomationScheduleDecision {
            enabled: false, next_fire_at_ms: None,
            diagnostic: previous_diagnostic.map(str::to_owned),
        });
    }
    match next_fire {
        Ok(next) => Ok(AutomationScheduleDecision {
            enabled: true, next_fire_at_ms: next, diagnostic: None,
        }),
        Err(error) if has_webhook => Ok(AutomationScheduleDecision {
            enabled: true, next_fire_at_ms: None, diagnostic: Some(error),
        }),
        Err(error) => Err(error),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct CronAdmissionReceipt {
    pub scheduled_at_ms: u64,
    pub run_id: String,
    pub next_fire_at_ms: Option<u64>,
    pub diagnostic: Option<String>,
}

pub fn cron_admission_receipt(
    scheduled_at_ms: u64,
    run_id: &str,
    next_fire: Result<Option<u64>, String>,
) -> CronAdmissionReceipt {
    let (next_fire_at_ms, diagnostic) = match next_fire {
        Ok(next) => (next, None),
        Err(error) => (None, Some(error)),
    };
    CronAdmissionReceipt { scheduled_at_ms, run_id: run_id.to_owned(), next_fire_at_ms, diagnostic }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectedAdmissionDecision {
    Admit,
    SkipDisabledWebhook,
    DefinitionChanged,
}

pub fn selected_admission_decision(
    definition_matches: bool,
    matching_enabled_webhook: Option<bool>,
) -> SelectedAdmissionDecision {
    if !definition_matches {
        SelectedAdmissionDecision::DefinitionChanged
    } else if matching_enabled_webhook == Some(false) {
        SelectedAdmissionDecision::SkipDisabledWebhook
    } else {
        SelectedAdmissionDecision::Admit
    }
}

pub fn has_enabled_webhook(automations: &[WorkflowAutomation], workflow: &str, event: &Value) -> bool {
    automations.iter().any(|automation| {
        automation.enabled && automation.workflow == workflow
            && automation.trigger.webhook.as_ref().is_some_and(|webhook| webhook_matches(webhook, event))
    })
}

pub struct CronOccurrence {
    pub automation_ref: String,
    pub automation_revision: u64,
    pub definition_revision: u64,
    pub scheduled_at_ms: u64,
}

impl CronOccurrence {
    pub fn request_key(&self, workflow: &str) -> String {
        format!("{workflow}:cron:{}", digest(self.event().to_string().as_bytes()))
    }

    pub fn legacy_request_key(&self, workflow: &str) -> String {
        format!("{workflow}:{}", digest(self.event().to_string().as_bytes()))
    }

    pub fn event(&self) -> Value {
        json!({
            "source": "cron",
            "event": "schedule",
            "automation_ref": self.automation_ref,
            "payload": {"scheduled_at_ms": self.scheduled_at_ms},
        })
    }

    pub fn matches_metadata(&self, metadata: Option<&Value>, matches_revision: impl FnOnce(u64) -> bool) -> bool {
        metadata.is_some_and(|metadata| {
            metadata["cron_automation_revision"].as_u64() == Some(self.automation_revision)
                && metadata["args"] == self.event()
                && metadata["definition_revision"].as_u64().is_some_and(matches_revision)
        })
    }
}

pub fn sync_automations(
    file: &mut WorkflowFile,
    definition: &WorkflowDefinition,
    now: u64,
    allow_invalid: bool,
    next_fire: &dyn Fn(&WorkflowTrigger, u64) -> io::Result<Option<u64>>,
) -> io::Result<()> {
    let prefix = format!("workflow:{}:", digest(definition.name.as_bytes()));
    let previous: BTreeMap<String, WorkflowAutomation> = file
        .automations
        .iter()
        .filter(|item| item.workflow == definition.name)
        .cloned()
        .map(|item| (item.automation_ref.clone(), item))
        .collect();
    for automation in previous.values() {
        file.automation_revisions.insert(automation.automation_ref.clone(), automation.revision);
    }
    file.automations
        .retain(|item| item.workflow != definition.name);
    let triggers = definition.triggers.clone().unwrap_or_default();
    let mut moved: Vec<_> = previous.values().filter(|existing| {
        let slot = existing.automation_ref.strip_prefix(&prefix).and_then(|index| index.parse::<usize>().ok());
        slot.and_then(|index| triggers.get(index)) != Some(&existing.trigger)
    }).collect();
    for (index, trigger) in triggers.iter().cloned().enumerate() {
        let automation_ref = format!("{prefix}{index}");
        let (next_fire_at_ms, diagnostic) = match next_fire(&trigger, now) {
            Ok(next) => (next, None),
            Err(error) if allow_invalid => (None, Some(error.to_string())),
            Err(error) => return Err(error),
        };
        let same_slot = previous.get(&automation_ref);
        let exact = same_slot.filter(|existing| existing.trigger == trigger);
        let matching = exact.or_else(|| moved.iter().position(|existing| existing.trigger == trigger).map(|index| moved.remove(index)));
        let existing = matching.or_else(|| same_slot.filter(|existing| !triggers.contains(&existing.trigger)));
        let mut automation = match existing {
            Some(existing) if exact.is_some() => existing.clone(),
            Some(existing) => WorkflowAutomation {
                revision: file.automation_revisions.get(&automation_ref).copied().unwrap_or(0) + 1,
                automation_ref,
                trigger,
                updated_at_ms: now,
                next_fire_at_ms: if existing.enabled
                    && (existing.trigger.cron.is_none() || existing.next_fire_at_ms.is_some())
                { next_fire_at_ms } else { None },
                ..existing.clone()
            },
            None => WorkflowAutomation {
                revision: file.automation_revisions.get(&automation_ref).copied().unwrap_or(0) + 1,
                automation_ref,
                workflow: definition.name.clone(),
                enabled: !allow_invalid || trigger.cron.is_none() || trigger.webhook.is_some(),
                trigger,
                created_at_ms: now,
                updated_at_ms: now,
                next_fire_at_ms: if allow_invalid { None } else { next_fire_at_ms },
                last_fired_at_ms: None,
                last_admitted_at_ms: None,
                last_run_id: None,
                diagnostic: None,
            },
        };
        if diagnostic.is_some() {
            automation.enabled &= automation.trigger.webhook.is_some();
            automation.next_fire_at_ms = None;
        }
        // An unchanged trigger keeps why its last admission was refused.
        if diagnostic.is_some() || exact.is_none() {
            automation.diagnostic = diagnostic;
        }
        file.automations.push(automation);
    }
    Ok(())
}

pub fn webhook_matches(trigger: &Value, event: &Value) -> bool {
    if trigger
        .get("source")
        .is_some_and(|source| source != &event["source"])
    {
        return false;
    }
    if trigger
        .get("event")
        .is_some_and(|kind| kind != &event["event"])
    {
        return false;
    }
    trigger
        .get("match")
        .and_then(Value::as_object)
        .is_none_or(|fields| {
            fields
                .iter()
                .all(|(key, value)| event["payload"].get(key) == Some(value))
        })
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_decision_table() {
        let d = |enabled, next| AutomationScheduleDecision { enabled, next_fire_at_ms: next, diagnostic: None };
        assert_eq!(automation_schedule_decision(false, false, Some("old"), Ok(Some(1))).unwrap(),
            AutomationScheduleDecision { enabled: false, next_fire_at_ms: None, diagnostic: Some("old".into()) });
        assert_eq!(automation_schedule_decision(true, false, Some("old"), Ok(Some(5))).unwrap(), d(true, Some(5)));
        assert_eq!(automation_schedule_decision(true, true, None, Err("bad".into())).unwrap().diagnostic.as_deref(), Some("bad"));
        assert_eq!(automation_schedule_decision(true, false, None, Err("bad".into())), Err("bad".into()));
    }

    #[test]
    fn admission_decisions() {
        for (definition_matches, webhook, expected) in [
            (false, None, SelectedAdmissionDecision::DefinitionChanged),
            (true, Some(false), SelectedAdmissionDecision::SkipDisabledWebhook),
            (true, Some(true), SelectedAdmissionDecision::Admit),
            (true, None, SelectedAdmissionDecision::Admit),
        ] {
            assert_eq!(selected_admission_decision(definition_matches, webhook), expected);
        }
        let receipt = cron_admission_receipt(9, "run", Err("e".into()));
        assert_eq!((receipt.next_fire_at_ms, receipt.diagnostic.as_deref()), (None, Some("e")));
    }

    #[test]
    fn webhook_matches_source_event_and_payload() {
        let event = json!({"source":"gh","event":"push","payload":{"branch":"main"}});
        for (trigger, expected) in [
            (json!({}), true),
            (json!({"source":"gh","event":"push","match":{"branch":"main"}}), true),
            (json!({"source":"other"}), false),
            (json!({"event":"pull"}), false),
            (json!({"match":{"branch":"dev"}}), false),
        ] {
            assert_eq!(webhook_matches(&trigger, &event), expected, "{trigger}");
        }
    }

    #[test]
    fn cron_occurrence_keys_and_metadata_matching() {
        let occurrence = CronOccurrence { automation_ref: "a".into(), automation_revision: 2, definition_revision: 3, scheduled_at_ms: 7 };
        assert!(occurrence.request_key("w").starts_with("w:cron:"));
        assert_ne!(occurrence.request_key("w"), occurrence.legacy_request_key("w"));
        let metadata = json!({"cron_automation_revision":2,"args":occurrence.event(),"definition_revision":3});
        assert!(occurrence.matches_metadata(Some(&metadata), |r| r == 3));
        assert!(!occurrence.matches_metadata(Some(&metadata), |r| r == 4));
        assert!(!occurrence.matches_metadata(None, |_| true));
    }

    #[test]
    fn sync_creates_one_automation_per_trigger_with_injected_cron() {
        let now = 1_000;
        let triggers = serde_json::from_value(json!([{"cron":"x"},{"webhook":{}}])).unwrap();
        let definition = WorkflowDefinition { name: "w".into(), source: "s".into(), triggers: Some(triggers), revision: 1, updated_at_ms: now, builtin: false, keep_days: None, used_at_ms: None };
        let mut file = WorkflowFile::default();
        sync_automations(&mut file, &definition, now, false, &|trigger, after| Ok(trigger.cron.as_ref().map(|_| after + 60))).unwrap();
        let next: Vec<_> = file.automations.iter().map(|a| a.next_fire_at_ms).collect();
        assert_eq!(next, [Some(1_060), None]);
        assert!(file.automations.iter().all(|a| a.enabled));
    }
}
