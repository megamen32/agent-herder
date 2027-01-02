use super::*;

/// Extract the object literal after `marker` (for example `export const on`),
/// tolerating single quotes and bare object keys, as JSON.
pub(super) fn source_export_object(source: &str, marker: &str) -> Option<Value> {
    let start = source.find(marker)?.checked_add(marker.len())?;
    let equals = source[start..].find('=')?.checked_add(start)?;
    let object_start = source[equals + 1..].find('{')?.checked_add(equals + 1)?;
    let mut depth = 0usize;
    let mut quote = None;
    let mut object_end = None;
    for (offset, character) in source[object_start..].char_indices() {
        match (quote, character) {
            (Some(current), value) if value == current => quote = None,
            (Some(_), _) => {}
            (None, '"' | '\'') => quote = Some(character),
            (None, '{') => depth += 1,
            (None, '}') if depth == 1 => {
                object_end = Some(object_start + offset + 1);
                break;
            }
            (None, '}') if depth > 0 => depth -= 1,
            _ => {}
        }
    }
    let object = source.get(object_start..object_end?)?;
    let mut json_object = String::with_capacity(object.len());
    let mut chars = object.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '\'' {
            json_object.push('"');
            for value in chars.by_ref() {
                if value == '\'' {
                    break;
                }
                json_object.push(value);
            }
            json_object.push('"');
        } else {
            json_object.push(character);
        }
    }
    let mut normalized = String::with_capacity(json_object.len());
    let mut chars = json_object.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;
    while let Some(character) = chars.next() {
        if in_string {
            normalized.push(character);
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
        } else if character == '"' {
            in_string = true;
            normalized.push(character);
        } else if character.is_ascii_alphabetic() || character == '_' {
            let mut identifier = character.to_string();
            while let Some(next) = chars.peek().copied()
                && (next.is_ascii_alphanumeric() || next == '_')
            {
                identifier.push(next);
                chars.next();
            }
            if chars.peek() == Some(&':') {
                normalized.push('"');
                normalized.push_str(&identifier);
                normalized.push('"');
            } else {
                normalized.push_str(&identifier);
            }
        } else {
            normalized.push(character);
        }
    }
    serde_json::from_str(&normalized.replace(",}", "}")).ok()
}

pub(super) fn workflow_triggers_from_source(source: &str) -> Option<Vec<catalog::WorkflowTrigger>> {
    let object = source_export_object(source, "export const on")?;
    let webhook = object.get("webhook").cloned();
    let cron = object
        .get("cron")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let resource = object
        .get("resource")
        .and_then(|value| serde_json::from_value(value.clone()).ok());
    (webhook.is_some() || cron.is_some() || resource.is_some()).then_some(vec![
        catalog::WorkflowTrigger {
            webhook,
            cron,
            resource,
        },
    ])
}

/// The source ships its schedule switched off (`export const on = { cron, enabled: false }`):
/// a new automation waits for the page, what the owner switched on stays.
pub(super) fn source_starts_disabled(source: &str) -> bool {
    source_export_object(source, "export const on")
        .and_then(|object| object.get("enabled").cloned())
        == Some(Value::Bool(false))
}
