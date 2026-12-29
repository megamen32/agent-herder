//! Store effects of workflow kinds: change of kind and manual use. The decisions
//! live in `workflows_core::lifetime`; neither effect adds a revision.
use super::super::*;
use workflows_core::lifetime::{reschedule_missed_cron, should_record_use, used_at_after_kind_change};

/// Set the kind of `file.workflows[index]`; an archived one comes back and its
/// missed cron times are scheduled from now instead of firing late.
pub(super) fn apply_kind(file: &mut WorkflowFile, index: usize, keep_days: Option<u32>, now: u64) -> WorkflowDefinition {
    let definition = &mut file.workflows[index];
    let was_archived = definition.is_archived(now);
    definition.used_at_ms = used_at_after_kind_change(was_archived, definition.used_at_ms, now);
    definition.keep_days = keep_days;
    let changed = definition.clone();
    if was_archived {
        reschedule_missed_cron(&mut file.automations, &changed.name, now, &next_workflow_cron);
    }
    changed
}

impl WorkflowRepository {
    /// Change only the kind of a saved workflow; `expected_revision` is honoured when given.
    pub(in crate::workflows) fn set_kind(
        &self,
        name: &str,
        keep_days: u32,
        expected_revision: Option<u64>,
    ) -> io::Result<WorkflowDefinition> {
        if Self::is_builtin_name(name) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workflow name is reserved for built-in definitions",
            ));
        }
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read_to_change()?;
        let now = self.now();
        let index = file
            .workflows
            .iter()
            .position(|item| item.name == name)
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "workflow not found"))?;
        let current_revision = file.workflows[index].revision.max(1);
        if expected_revision.is_some_and(|expected| expected != current_revision) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "workflow revision conflict"));
        }
        if file.workflows[index].keep_days == Some(keep_days) && !file.workflows[index].is_archived(now) {
            return Ok(file.workflows[index].clone());
        }
        let changed = apply_kind(&mut file, index, Some(keep_days), now);
        self.write(&file)?;
        Ok(changed)
    }

    /// Record a manual run: it prolongs a temporary workflow. Most runs write nothing.
    /// Returns whether the run brought an archived workflow back.
    pub(in crate::workflows) fn record_manual_use(&self, name: &str) -> io::Result<bool> {
        let now = self.now();
        let Some(current) = self.read()?.workflows.iter().find(|item| item.name == name).cloned() else {
            return Ok(false);
        };
        let was_archived = current.is_archived(now);
        if !should_record_use(current.keep_days, current.used_at_ms, now) {
            return Ok(was_archived);
        }
        let _guard = self.lock.lock().map_err(lock_error)?;
        let _file_guard = self.lock_file()?;
        let mut file = self.read_to_change()?;
        let Some(definition) = file.workflows.iter_mut().find(|item| item.name == name) else {
            return Ok(was_archived);
        };
        let archived = definition.is_archived(now);
        definition.used_at_ms = Some(now);
        if archived {
            reschedule_missed_cron(&mut file.automations, name, now, &next_workflow_cron);
        }
        self.write(&file)?;
        Ok(was_archived)
    }
}
