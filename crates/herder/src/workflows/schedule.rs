use super::*;
pub use workflows_core::schedule::{
    CronOccurrence, SelectedAdmissionDecision, automation_schedule_decision, cron_admission_receipt,
    has_enabled_webhook, selected_admission_decision,
};
#[cfg(test)]
pub use workflows_core::schedule::{AutomationScheduleDecision, CronAdmissionReceipt, webhook_matches};

pub(super) fn sync_automations(
    file: &mut WorkflowFile,
    definition: &WorkflowDefinition,
    now: u64,
    allow_invalid: bool,
) -> io::Result<()> {
    workflows_core::schedule::sync_automations(file, definition, now, allow_invalid, &next_workflow_cron)
}

/// Host-side matching of a cron occurrence against a stored run.
pub(super) trait CronOccurrenceExt {
    fn matches_run(&self, run: &JobRecord) -> bool;
    fn matches_admission(&self, run: &JobRecord, matches_revision: impl FnOnce(u64) -> bool) -> bool;
}

impl CronOccurrenceExt for CronOccurrence {
    fn matches_run(&self, run: &JobRecord) -> bool {
        self.matches_admission(run, |revision| revision == self.definition_revision)
    }
    fn matches_admission(&self, run: &JobRecord, matches_revision: impl FnOnce(u64) -> bool) -> bool {
        self.matches_metadata(run.metadata.as_ref(), matches_revision)
    }
}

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
                revision: 1, updated_at_ms: now, builtin: false, keep_days: None, used_at_ms: None,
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

