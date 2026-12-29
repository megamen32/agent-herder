use super::*;
#[cfg(test)]
#[path = "cron_host_tests.rs"]
mod tests;

#[derive(Debug, PartialEq, Eq)]
enum CronReceiptDecision<'a, T> { UseReceipt(&'a T), Admit, Skip }

fn cron_receipt_decision<'a, T>(current: Option<(&'a T, bool)>, legacy: Option<&'a T>) -> CronReceiptDecision<'a, T> {
    match (current, legacy) {
        (Some((receipt, true)), _) => CronReceiptDecision::UseReceipt(receipt),
        (Some((_, false)), _) => CronReceiptDecision::Skip,
        (None, Some(receipt)) => CronReceiptDecision::UseReceipt(receipt),
        (None, None) => CronReceiptDecision::Admit,
    }
}

impl WorkflowRepository {
    pub(super) fn claim_due_cron(&self, now: u64) -> io::Result<Vec<CronOccurrence>> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let file = self.read()?;
        let mut due = Vec::new();
        for automation in &file.automations {
            let Some(scheduled_at) = automation.next_fire_at_ms else {
                continue;
            };
            // An archived workflow's cron does not fire; coming back schedules it anew from then.
            if automation.enabled && scheduled_at <= now
                && let Some(definition) = file.workflows.iter().find(|item| item.name == automation.workflow)
                && !definition.is_archived(now)
            {
                due.push(CronOccurrence {
                    automation_ref: automation.automation_ref.clone(),
                    automation_revision: automation.revision,
                    definition_revision: definition.revision,
                    scheduled_at_ms: scheduled_at,
                });
            }
        }
        Ok(due)
    }

    pub(super) fn admit_cron(
        &self,
        occurrence: &CronOccurrence,
        jobs: &JobRegistry,
        admit: impl FnOnce(&WorkflowDefinition) -> Option<JobRecord>,
    ) -> io::Result<()> {
        self.admit_cron_with_next_fire(occurrence, jobs, admit, |trigger, scheduled_at| {
            next_workflow_cron(trigger, self.now().max(scheduled_at))
        })
    }

    pub(super) fn admit_cron_with_next_fire(
        &self,
        occurrence: &CronOccurrence,
        jobs: &JobRegistry,
        admit: impl FnOnce(&WorkflowDefinition) -> Option<JobRecord>,
        calculate_next: impl FnOnce(&crate::mcp::catalog::WorkflowTrigger, u64) -> io::Result<Option<u64>>,
    ) -> io::Result<()> {
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read_to_change()?;
        let scheduled_at = occurrence.scheduled_at_ms;
        let Some(automation) = file.automations.iter_mut().find(|item| {
            item.automation_ref == occurrence.automation_ref
                && item.revision == occurrence.automation_revision
                && item.enabled
                && item.next_fire_at_ms == Some(scheduled_at)
        }) else { return Ok(()); };
        let Some(definition) = file.workflows.iter().find(|item| {
            item.name == automation.workflow && item.revision == occurrence.definition_revision
        }) else { return Ok(()); };
        // Recover the durable admission before compiling or starting the current definition.
        let request_key = occurrence.request_key(&definition.name);
        let existing = jobs.find("workflow", &request_key)?;
        let legacy_key = occurrence.legacy_request_key(&definition.name);
        let matches_receipt = |run: &JobRecord| occurrence.matches_admission(run, |revision| {
            revision > 0 && revision <= occurrence.definition_revision
        });
        let legacy = if existing.is_none() {
            jobs.find("workflow", &legacy_key)?.filter(|run| matches_receipt(run))
        } else { None };
        let run = match cron_receipt_decision(existing.as_ref().map(|run| (run, matches_receipt(run))), legacy.as_ref()) {
            CronReceiptDecision::UseReceipt(run) => Some(run.clone()),
            CronReceiptDecision::Admit => admit(definition).filter(|run| occurrence.matches_run(run)),
            CronReceiptDecision::Skip => None,
        };
        let Some(run) = run else {
            return Ok(());
        };
        let receipt = cron_admission_receipt(
            scheduled_at, &run.id,
            calculate_next(&automation.trigger, scheduled_at).map_err(|error| error.to_string()),
        );
        automation.last_fired_at_ms = Some(receipt.scheduled_at_ms);
        automation.last_run_id = Some(receipt.run_id);
        automation.next_fire_at_ms = receipt.next_fire_at_ms;
        automation.diagnostic = receipt.diagnostic;
        self.write(&file)
    }

}
