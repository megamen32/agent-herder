//! MCP answers about workflow kinds (permanent or temporary): the save request,
//! the list with its archive, and the notes that teach an agent how to change a kind.
use super::*;
use workflows_core::lifetime::{Lifetime, kind_name, validate_keep_days};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum SaveRequest {
    Source { source: String, keep_days: Option<u32> },
    KindOnly(u32),
}

/// Pure: what a workflow_save call asks for, or the refusal code and reason.
pub(super) fn save_request(
    source: Option<String>,
    keep_days: Option<u64>,
    has_triggers: bool,
) -> Result<SaveRequest, (&'static str, String)> {
    let keep_days = keep_days
        .map(validate_keep_days)
        .transpose()
        .map_err(|message| ("workflow_invalid_keep_days", message))?;
    match (source, keep_days) {
        (Some(source), keep_days) => Ok(SaveRequest::Source { source, keep_days }),
        (None, Some(_)) if has_triggers => Err((
            "workflow_source_required",
            "triggers change only with source; give source, or name + keep_days alone to change the kind".into(),
        )),
        (None, Some(days)) => Ok(SaveRequest::KindOnly(days)),
        (None, None) => Err((
            "workflow_source_required",
            "give source to save a workflow, or name + keep_days alone to change only its kind".into(),
        )),
    }
}

/// Pure: one row of workflow_list.
pub(super) fn list_row(workflow: &WorkflowDefinition, now: u64) -> Value {
    let mut row = json!({
        "name": workflow.name, "triggers": workflow.triggers, "builtin": workflow.builtin,
        "source_bytes": workflow.source.len(), "revision": workflow.revision,
        "updated_at_ms": workflow.updated_at_ms, "kind": kind_name(workflow.keep_days),
        "used_at_ms": workflow.used_at_ms,
    });
    if let Some(expires_at_ms) = workflow.lifetime(now).expires_at_ms() {
        row["expires_at_ms"] = json!(expires_at_ms);
    }
    row
}

/// Pure: workflow_list hides archived workflows unless `archived` asks for exactly those.
pub(super) fn list_answer(workflows: &[WorkflowDefinition], now: u64, archived: bool) -> Value {
    let (gone, live): (Vec<_>, Vec<_>) = workflows.iter().partition(|workflow| workflow.is_archived(now));
    let shown = if archived { &gone } else { &live };
    json!({
        "workflows": shown.iter().map(|workflow| list_row(workflow, now)).collect::<Vec<_>>(),
        "archived": gone.len(),
        "hint": "workflow get {name} returns the source; archived=true lists expired temporary workflows, a manual run brings one back",
    })
}

/// Pure: the kind and its date, and one sentence on how to change it.
pub(super) fn save_answer(definition: &WorkflowDefinition, now: u64) -> Value {
    let lifetime = definition.lifetime(now);
    let note = match lifetime {
        Lifetime::Permanent => "Permanent: stays in workflow_list. Save name + keep_days N (1-365) to make it temporary.".to_owned(),
        Lifetime::Temporary { .. } => format!(
            "Temporary: leaves workflow_list after {} days without a save or manual run (expires_at_ms). Save name + keep_days 0 to keep it for good.",
            definition.keep_days.unwrap_or_default()
        ),
        Lifetime::Archived { .. } => "Archived: hidden from workflow_list until a manual run brings it back. Save name + keep_days 0 to keep it for good.".to_owned(),
    };
    json!({
        "workflow": definition, "kind": kind_name(definition.keep_days),
        "expires_at_ms": lifetime.expires_at_ms(), "note": note,
    })
}

/// Pure: automations stay visible when their workflow is archived, marked so.
pub(super) fn automation_rows(automations: &[WorkflowAutomation], workflows: &[WorkflowDefinition], now: u64) -> Vec<Value> {
    automations.iter().map(|automation| {
        let mut row = json!(automation);
        row["archived"] = json!(workflows.iter().any(|workflow| workflow.name == automation.workflow && workflow.is_archived(now)));
        row
    }).collect()
}

impl WorkflowApplication {
    pub(super) fn list_call(&self, archived: bool) -> CallToolResult {
        match self.workflows.list() {
            Ok(workflows) => CallToolResult::structured(list_answer(&workflows, self.workflows.now(), archived)),
            Err(_) => Self::error("workflow_store_unavailable"),
        }
    }

    pub(super) fn automations_call(&self, name: Option<&str>) -> CallToolResult {
        match (self.workflows.list_automations(name), self.workflows.list()) {
            (Ok(automations), Ok(workflows)) => CallToolResult::structured(json!({
                "automations": automation_rows(&automations, &workflows, self.workflows.now()),
            })),
            _ => Self::error("workflow_store_unavailable"),
        }
    }

    pub(super) fn save_call(&self, saved: io::Result<WorkflowDefinition>) -> CallToolResult {
        match saved {
            Ok(definition) => CallToolResult::structured(save_answer(&definition, self.workflows.now())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Self::error("workflow_not_found"),
            Err(error) if error.kind() == io::ErrorKind::InvalidInput => {
                let message = error.to_string();
                let code = match message.as_str() {
                    "workflow revision conflict" => "workflow_revision_conflict",
                    "workflow name is reserved for built-in definitions" => "workflow_name_reserved",
                    _ => "workflow_invalid_definition",
                };
                Self::detailed_error(code, &message)
            }
            Err(_) => Self::error("workflow_store_unavailable"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn definition(keep_days: Option<u32>, updated_at_ms: u64) -> WorkflowDefinition {
        WorkflowDefinition {
            name: format!("w{keep_days:?}"), source: "s".into(), triggers: None, revision: 1,
            updated_at_ms, builtin: false, keep_days, used_at_ms: None,
        }
    }

    #[test]
    fn save_request_table() {
        let source = || Some("s".to_owned());
        for (source, keep, triggers, expected) in [
            (source(), None, false, Ok(SaveRequest::Source { source: "s".into(), keep_days: None })),
            (source(), Some(0), true, Ok(SaveRequest::Source { source: "s".into(), keep_days: Some(0) })),
            (None, Some(7), false, Ok(SaveRequest::KindOnly(7))),
            (None, Some(7), true, Err("workflow_source_required")),
            (None, None, false, Err("workflow_source_required")),
            (source(), Some(366), false, Err("workflow_invalid_keep_days")),
            (None, Some(400), false, Err("workflow_invalid_keep_days")),
        ] {
            assert_eq!(save_request(source, keep, triggers).map_err(|(code, _)| code), expected);
        }
    }

    #[test]
    fn list_hides_archived_and_counts_them() {
        let day = workflows_core::lifetime::DAY_MS;
        let now = 100 * day;
        let workflows = [definition(None, 0), definition(Some(0), 0), definition(Some(14), now - 15 * day), definition(Some(14), now)];
        let names = |answer: &Value| answer["workflows"].as_array().unwrap().iter()
            .map(|row| row["name"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        let live = list_answer(&workflows, now, false);
        assert_eq!(names(&live), ["wNone", "wSome(0)", "wSome(14)"]);
        assert_eq!(live["archived"], 1);
        let gone = list_answer(&workflows, now, true);
        assert_eq!(names(&gone), ["wSome(14)"]);
        assert_eq!(gone["workflows"][0]["expires_at_ms"], json!(now - day));
        assert_eq!(live["workflows"][0]["kind"], "permanent");
        assert!(live["workflows"][0].get("expires_at_ms").is_none());
        assert_eq!(live["workflows"][2]["kind"], "temporary");
        assert_eq!(live["workflows"][2]["expires_at_ms"], json!(now + 14 * day));
    }

    #[test]
    fn save_answer_names_the_kind_and_how_to_change_it() {
        let temporary = save_answer(&definition(Some(14), 5), 5);
        assert_eq!((temporary["kind"].as_str(), temporary["expires_at_ms"].as_u64()), (Some("temporary"), Some(5 + 14 * workflows_core::lifetime::DAY_MS)));
        assert!(temporary["note"].as_str().unwrap().contains("keep_days 0"));
        let permanent = save_answer(&definition(Some(0), 5), 5);
        assert_eq!((permanent["kind"].as_str(), permanent["expires_at_ms"].is_null()), (Some("permanent"), true));
        assert!(permanent["note"].as_str().unwrap().contains("keep_days N"));
    }
}
