use super::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_preserves_disabled_schedule_when_triggers_move_or_stay() {
        let triggers = |first, second| serde_json::from_value(json!([
            {"cron": first}, {"cron": second}
        ])).unwrap();
        for (first, second) in [("1 * * * *", "2 * * * *"), ("2 * * * *", "1 * * * *")] {
            let now = 1_700_000_000_000;
            let mut file = WorkflowFile::default();
            let mut definition = WorkflowDefinition {
                name: "sample".into(), source: "source".into(),
                triggers: Some(triggers("1 * * * *", "2 * * * *")),
                revision: 1, updated_at_ms: now, builtin: false,
            };
            sync_automations(&mut file, &definition, now, false).unwrap();
            let disabled = &mut file.automations[0];
            disabled.enabled = false;
            disabled.next_fire_at_ms = None;
            definition.triggers = Some(triggers(first, second));
            sync_automations(&mut file, &definition, now, false).unwrap();
            assert_eq!(file.automations.len(), 2);
            for automation in &file.automations {
                let disabled = automation.trigger.cron.as_deref() == Some("1 * * * *");
                assert_eq!(automation.enabled, !disabled);
                assert_eq!(automation.next_fire_at_ms.is_none(), disabled);
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct AutomationScheduleDecision {
    pub(super) enabled: bool,
    pub(super) next_fire_at_ms: Option<u64>,
    pub(super) diagnostic: Option<String>,
}

pub(super) fn automation_schedule_decision(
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
pub(super) struct CronAdmissionReceipt {
    pub(super) scheduled_at_ms: u64,
    pub(super) run_id: String,
    pub(super) next_fire_at_ms: Option<u64>,
    pub(super) diagnostic: Option<String>,
}

pub(super) fn cron_admission_receipt(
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
pub(super) enum SelectedAdmissionDecision {
    Admit,
    SkipDisabledWebhook,
    DefinitionChanged,
}

pub(super) fn selected_admission_decision(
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

pub(super) fn has_enabled_webhook(automations: &[WorkflowAutomation], workflow: &str, event: &Value) -> bool {
    automations.iter().any(|automation| {
        automation.enabled && automation.workflow == workflow
            && automation.trigger.webhook.as_ref().is_some_and(|webhook| webhook_matches(webhook, event))
    })
}

pub(super) struct CronOccurrence {
    pub(super) automation_ref: String,
    pub(super) automation_revision: u64,
    pub(super) definition_revision: u64,
    pub(super) scheduled_at_ms: u64,
}

impl CronOccurrence {
    pub(super) fn request_key(&self, workflow: &str) -> String {
        format!("{workflow}:cron:{}", digest(self.event().to_string().as_bytes()))
    }

    pub(super) fn legacy_request_key(&self, workflow: &str) -> String {
        format!("{workflow}:{}", digest(self.event().to_string().as_bytes()))
    }

    pub(super) fn event(&self) -> Value {
        json!({
            "source": "cron",
            "event": "schedule",
            "automation_ref": self.automation_ref,
            "payload": {"scheduled_at_ms": self.scheduled_at_ms},
        })
    }

    pub(super) fn matches_run(&self, run: &JobRecord) -> bool {
        self.matches_admission(run, |revision| revision == self.definition_revision)
    }

    pub(super) fn matches_admission(&self, run: &JobRecord, matches_revision: impl FnOnce(u64) -> bool) -> bool {
        run.metadata.as_ref().is_some_and(|metadata| {
            metadata["cron_automation_revision"].as_u64() == Some(self.automation_revision)
                && metadata["args"] == self.event()
                && metadata["definition_revision"].as_u64().is_some_and(matches_revision)
        })
    }
}

pub(super) fn sync_automations(
    file: &mut WorkflowFile,
    definition: &WorkflowDefinition,
    now: u64,
    allow_invalid: bool,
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
        let (next_fire_at_ms, diagnostic) = match next_workflow_cron(&trigger, now) {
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
                last_run_id: None,
                diagnostic: None,
            },
        };
        if diagnostic.is_some() {
            automation.enabled &= automation.trigger.webhook.is_some();
            automation.next_fire_at_ms = None;
        }
        automation.diagnostic = diagnostic;
        file.automations.push(automation);
    }
    Ok(())
}

pub(super) fn next_workflow_cron(
    trigger: &crate::mcp::catalog::WorkflowTrigger,
    after: u64,
) -> io::Result<Option<u64>> {
    trigger
        .cron
        .as_deref()
        .map(|expression| {
            let schedule = crate::application::scoped_stop::wait_automation::parse_cron(expression)
                .map_err(|code| io::Error::new(io::ErrorKind::InvalidInput, code))?;
            // Workflow schedules must have an annual occurrence. 2001 and 2002 are
            // ordinary years, so the existing 366-day search cannot accept a
            // leap-only schedule merely because the current date precedes Feb 29.
            const ORDINARY_YEAR_START_MS: u64 = 978_307_200_000; // 2001-01-01 UTC
            schedule.next_fire(ORDINARY_YEAR_START_MS, "UTC")
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "workflow_cron_interval_unsupported"))?;
            schedule.next_fire(after, "UTC")
                .map_err(|code| io::Error::new(io::ErrorKind::InvalidInput, code))
        })
        .transpose()
}

pub(super) fn webhook_matches(trigger: &Value, event: &Value) -> bool {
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

