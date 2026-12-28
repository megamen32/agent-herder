use super::*;

pub(crate) const WORKFLOW_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh"];

/// Normalize a workflow effort at the host boundary so every adapter sees a
/// supported Codex spelling and invalid values fail the current step.
pub(crate) fn normalize_effort(value: Option<&str>) -> Result<Option<String>, String> {
    let Some(value) = value else {
        return Ok(None);
    };
    let normalized = if value == "light" { "low" } else { value };
    if WORKFLOW_EFFORTS.contains(&normalized) {
        Ok(Some(normalized.to_owned()))
    } else {
        Err(format!(
            "invalid workflow reasoning effort '{value}', expected one of {} or light",
            WORKFLOW_EFFORTS.join(", ")
        ))
    }
}

pub(crate) fn default_effort(model: Option<&str>) -> Option<&'static str> {
    let model = model?.to_ascii_lowercase();
    [("terra", "high"), ("sol", "medium"), ("astra", "low")]
        .into_iter()
        .find_map(|(family, effort)| model.contains(family).then_some(effort))
}

pub(crate) fn effective_effort(
    model: Option<&str>,
    step_effort: Option<&str>,
    options_effort: Option<&str>,
) -> Result<Option<String>, String> {
    let step_effort = normalize_effort(step_effort)?;
    if step_effort.is_some() {
        return Ok(step_effort);
    }
    Ok(normalize_effort(options_effort)?.or_else(|| default_effort(model).map(str::to_owned)))
}

pub(crate) fn native_dispatch(harness: Option<&str>, remote: bool) -> bool {
    let id = harness.unwrap_or(if remote { "" } else { manifest::DEFAULT });
    manifest::caps(&id.to_ascii_lowercase()).native_workflow_turns
}

pub(crate) fn model_for_create(is_codex: bool, forward_model: bool, model: Option<&str>) -> Option<String> {
    (is_codex || forward_model)
        .then(|| model.map(str::to_owned))
        .flatten()
}
