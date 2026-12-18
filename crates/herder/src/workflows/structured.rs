use super::*;

/// Parse and validate the one structured answer accepted from a child.
pub fn parse_structured(text: &str, schema: &Value) -> Result<Value, Vec<String>> {
    parse_structured_with_constraint(text, schema, None)
}

pub(crate) fn parse_structured_with_constraint(
    text: &str,
    schema: &Value,
    constraint: Option<&Value>,
) -> Result<Value, Vec<String>> {
    let trimmed = text.trim();
    let body = if trimmed.starts_with("```") {
        trimmed
            .split_once('\n')
            .and_then(|(_, body)| body.strip_suffix("```"))
            .map(str::trim)
            .unwrap_or(trimmed)
    } else {
        trimmed
    };
    let Some(start) = body.find('{') else {
        return Err(vec!["structured answer must contain a JSON object".into()]);
    };
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut end = None;
    for (offset, character) in body[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if character == '\\' {
                escaped = true;
            } else if character == '"' {
                in_string = false;
            }
            continue;
        }
        match character {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end = Some(start + offset + character.len_utf8());
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(end) = end else {
        return Err(vec![
            "structured answer contains an incomplete JSON object".into(),
        ]);
    };
    let value = match serde_json::from_str::<Value>(&body[start..end]) {
        Ok(value) => value,
        Err(error) => return Err(vec![format!("structured JSON is invalid: {error}")]),
    };
    for schema in std::iter::once(schema).chain(constraint) {
        let validator = jsonschema::validator_for(schema)
            .map_err(|error| vec![format!("schema is invalid: {error}")])?;
        let errors: Vec<String> = validator
            .iter_errors(&value)
            .map(|error| error.to_string())
            .collect();
        if !errors.is_empty() {
            return Err(errors);
        }
    }
    Ok(value)
}
