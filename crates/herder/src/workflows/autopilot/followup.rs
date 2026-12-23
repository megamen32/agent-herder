//! The chat goes on as soon as its summarizer or leader has answered, not at the next minute: a finished
//! ask starts one extra discovery sweep. The sweep keeps its own read pace (`pace`), so it adds no chat read;
//! a chat that is not read is settled from its record, which is all an answer needs. A sweep that could not
//! be started changes nothing: the minute cron picks the answer up as before.
use super::{ask_run::ASK_WORKFLOW, tick_edge::WORKFLOW};
use crate::{application::automation_jobs::JobState, workflows::WorkflowApplication};
use serde_json::json;

/// Pure: a run whose end lets a chat go on. A failed ask is asked again on the schedule of the minute ticks.
pub(in crate::workflows) fn lets_a_chat_go_on(request_key: &str, state: &JobState) -> bool {
    *state == JobState::Completed && request_key.strip_prefix(ASK_WORKFLOW).is_some_and(|rest| rest.starts_with(':'))
}

impl WorkflowApplication {
    /// Effect: one sweep for the finished ask `ask_id` (the same ask never starts two), when the cron is enabled.
    pub(in crate::workflows) fn sweep_after_ask(&self, ask_id: &str) {
        let enabled = self.workflows.list_automations(Some(WORKFLOW)).is_ok_and(|all| all.iter().any(|automation| automation.enabled));
        let Some(definition) = self.workflows.get(WORKFLOW).ok().flatten().filter(|_| enabled) else { return };
        let _ = self.admit_workflow_run(definition.name, definition.source, json!({}), None, Some(format!("after-ask:{ask_id}")), None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflows::autopilot::tick_edge;

    #[test]
    fn table_only_an_answered_ask_lets_a_chat_go_on() {
        for (key, state, expected) in [
            ("autopilot-ask:manual:1", JobState::Completed, true),
            ("autopilot-ask:manual:1", JobState::Failed, false),
            ("autopilot-ask:manual:1", JobState::Waiting, false),
            ("autopilot-asking:manual:1", JobState::Completed, false),
            ("autopilot-discovery:manual:1", JobState::Completed, false),
        ] {
            assert_eq!(lets_a_chat_go_on(key, &state), expected, "{key} {state:?}");
        }
    }

    /// The answer of the leader waited up to a minute for the next cron sweep, at every step of a chat.
    #[tokio::test]
    async fn an_answered_ask_starts_one_sweep_at_once_while_the_cron_is_enabled() {
        for (enabled, expected) in [(true, 1), (false, 0)] {
            let directory = tempfile::tempdir().unwrap();
            let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
            tick_edge::register(&app.workflows, true).unwrap();
            tick_edge::register(&app.workflows, enabled).unwrap();
            let ask = app.jobs.start("workflow", "autopilot-ask:manual:1", None).unwrap();
            for first in [true, false] {
                assert_eq!(app.record(&ask.id, JobState::Completed, None, Some(json!("ok")), json!({})), first);
            }
            let sweeps = app.jobs.list().unwrap().into_iter().filter(|job| job.request_key.starts_with("autopilot-discovery:")).count();
            assert_eq!(sweeps, expected, "enabled={enabled}");
        }
    }
}
