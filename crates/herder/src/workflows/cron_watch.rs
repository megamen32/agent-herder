//! An outside observer reads the same atomic store as the scheduler, without
//! acquiring a writer lock, migrating the file or starting a workflow host.
use super::{definition::store_cache, lock_error, WorkflowFile};
use std::{
    io,
    path::{Path, PathBuf},
    sync::Mutex,
};

const STALL_MS: u64 = 5 * 60 * 1000;

#[derive(Debug, PartialEq, Eq)]
pub enum CronHealth {
    NoSchedule,
    BeforeDeadline { deadline_ms: u64 },
    Stalled { since_ms: u64 },
}

pub struct CronWatch {
    path: PathBuf,
    cache: Mutex<store_cache::StoreCache>,
}

impl CronWatch {
    pub fn open(path: &Path) -> Self {
        Self {
            path: path.to_owned(),
            cache: Mutex::default(),
        }
    }

    /// BeforeDeadline lets the observer wake at the boundary, not a poll after it.
    pub fn health_at(&self, now: u64) -> io::Result<CronHealth> {
        // A wrong path must not be reported as a healthy empty schedule.
        std::fs::metadata(&self.path)?;
        let file = self.cache.lock().map_err(lock_error)?.read(&self.path)?;
        Ok(cron_health(
            now,
            oldest_scheduled(&file, now),
            latest_admission(&file),
        ))
    }
}

fn oldest_scheduled(file: &WorkflowFile, now: u64) -> Option<u64> {
    file.automations
        .iter()
        .filter_map(|automation| {
            super::cron_host::scheduled_definition(automation, &file.workflows, now)
                .map(|(due, _)| due)
        })
        .min()
}

fn latest_admission(file: &WorkflowFile) -> Option<u64> {
    file.automations
        .iter()
        .filter_map(|item| item.last_admitted_at_ms.max(item.last_fired_at_ms))
        .max()
}

fn cron_health(now: u64, oldest_scheduled: Option<u64>, last_admitted: Option<u64>) -> CronHealth {
    let Some(oldest) = oldest_scheduled else {
        return CronHealth::NoSchedule;
    };
    let since_ms = oldest.max(last_admitted.unwrap_or(0));
    let deadline_ms = since_ms.saturating_add(STALL_MS);
    if now >= deadline_ms {
        CronHealth::Stalled { since_ms }
    } else {
        CronHealth::BeforeDeadline { deadline_ms }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::catalog::WorkflowTrigger;
    use workflows_core::store_model::{WorkflowAutomation, WorkflowDefinition};

    #[test]
    fn stall_boundary_needs_a_schedule_and_five_minutes_without_admission() {
        let due = 5000;
        let deadline = due + STALL_MS;
        assert_eq!(cron_health(deadline, None, None), CronHealth::NoSchedule);
        assert_eq!(
            cron_health(deadline - 1, Some(due), None),
            CronHealth::BeforeDeadline {
                deadline_ms: deadline
            }
        );
        assert_eq!(
            cron_health(deadline, Some(due), None),
            CronHealth::Stalled { since_ms: due }
        );
        let admitted = due + 40;
        assert_eq!(
            cron_health(deadline, Some(due), Some(admitted)),
            CronHealth::BeforeDeadline {
                deadline_ms: admitted + STALL_MS
            }
        );
        assert_eq!(
            cron_health(admitted + STALL_MS, Some(due), Some(admitted)),
            CronHealth::Stalled { since_ms: admitted }
        );
    }

    #[test]
    fn considers_only_active_schedules_but_counts_successes_from_disabled_ones() {
        let definition = |name: &str, keep_days| WorkflowDefinition {
            name: name.into(),
            source: String::new(),
            revision: 1,
            updated_at_ms: 0,
            triggers: None,
            builtin: false,
            keep_days,
            used_at_ms: None,
        };
        let row = |name: &str, enabled, due, admitted| WorkflowAutomation {
            automation_ref: name.into(),
            workflow: name.into(),
            trigger: WorkflowTrigger {
                cron: Some("* * * * *".into()),
                webhook: None,
                resource: None,
            },
            enabled,
            revision: 1,
            created_at_ms: 0,
            updated_at_ms: 0,
            next_fire_at_ms: Some(due),
            last_fired_at_ms: Some(due - 1),
            last_admitted_at_ms: admitted,
            last_run_id: None,
            diagnostic: None,
        };
        let file = WorkflowFile {
            workflows: vec![
                definition("active", None),
                definition("disabled", None),
                definition("archived", Some(1)),
            ],
            automations: vec![
                row("active", true, 30, None),
                row("disabled", false, 10, Some(40)),
                row("archived", true, 20, None),
                row("missing", true, 1, None),
            ],
            ..Default::default()
        };
        assert_eq!(oldest_scheduled(&file, 24 * 60 * 60 * 1000 + 1), Some(30));
        assert_eq!(latest_admission(&file), Some(40));
    }
}
