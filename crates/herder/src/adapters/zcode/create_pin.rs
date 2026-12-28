use serde_json::Value;

pub fn parse_pin(pin: &str) -> Option<(&str, &str, &str)> {
    if pin.len() > 512 || pin.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let (base, reasoning) = pin.split_once('$')?;
    let (provider, model) = base.split_once('/')?;
    if [provider, model, reasoning]
        .iter()
        .any(|s| s.is_empty() || s.contains(['/', '$']))
    {
        return None;
    }
    Some((provider, model, reasoning))
}

/// Validate the native catalog observation before a caller may issue a create.
pub fn pinned_options(
    pin: &str,
    listed: &Value,
    catalog: &Value,
    options: &Value,
) -> Result<Value, &'static str> {
    let (provider, model, reasoning) = parse_pin(pin).ok_or("invalid pin")?;
    let mut options = options.as_object().cloned().ok_or("invalid options")?;
    if options.get("model").is_some_and(|value| value != pin) {
        return Err("conflicting model");
    }
    let listed = listed.as_array().ok_or("invalid models")?;
    let base = format!("{provider}/{model}");
    if listed.iter().any(|v| !v.is_string()) || !listed.iter().any(|v| v == &base || v == pin) {
        return Err("model unavailable");
    }
    let entries = catalog
        .pointer("/settings/model/available")
        .and_then(Value::as_array)
        .ok_or("catalog unavailable")?;
    let matches: Vec<_> = entries
        .iter()
        .filter(|entry| {
            entry.pointer("/ref/providerId") == Some(&Value::from(provider))
                && entry.pointer("/ref/modelId") == Some(&Value::from(model))
        })
        .collect();
    let [entry] = matches.as_slice() else {
        return Err("ambiguous catalog");
    };
    let levels = entry
        .pointer("/reasoning/levels")
        .and_then(Value::as_array)
        .ok_or("reasoning unavailable")?;
    if levels.iter().any(|level| !level["value"].is_string())
        || levels
            .iter()
            .filter(|level| level["value"] == reasoning)
            .count()
            != 1
    {
        return Err("reasoning unavailable");
    }
    options.insert("model".into(), Value::from(pin));
    Ok(Value::Object(options))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const PIN: &str = "provider/model$enabled";

    fn catalog() -> Value {
        json!({"settings":{"model":{"available":[{"ref":{"providerId":"provider","modelId":"model"},"reasoning":{"levels":[{"value":"disabled"},{"value":"enabled"}]}}]}}})
    }

    #[test]
    fn validates_exact_pin_syntax() {
        for invalid in [
            "",
            "provider/model",
            "provider/model$",
            "provider/model$enabled ",
            "provider/model$enabled\n",
            "a/b$c$d",
            "/b$c",
        ] {
            assert!(parse_pin(invalid).is_none(), "{invalid:?}");
        }
        assert!(parse_pin(PIN).is_some());
    }

    #[test]
    fn checks_native_catalog_and_caller_before_create() {
        let listed = json!(["provider/model"]);
        let options = json!({"name":"owned", "cwd":"/workspace"});
        assert_eq!(
            pinned_options(PIN, &listed, &catalog(), &options).unwrap()["model"],
            PIN
        );
        assert!(pinned_options(PIN, &json!([]), &catalog(), &options).is_err());
        assert!(
            pinned_options(
                PIN,
                &listed,
                &catalog(),
                &json!({"model":"provider/model$disabled"})
            )
            .is_err()
        );
        let mut bad = catalog();
        bad["settings"]["model"]["available"][0]["reasoning"]["levels"] =
            json!([{"value":"disabled"}]);
        assert!(pinned_options(PIN, &listed, &bad, &options).is_err());
        let mut duplicate = catalog();
        duplicate["settings"]["model"]["available"]
            .as_array_mut()
            .unwrap()
            .push(catalog()["settings"]["model"]["available"][0].clone());
        assert!(pinned_options(PIN, &listed, &duplicate, &options).is_err());
        assert!(pinned_options(PIN, &listed, &Value::Null, &options).is_err());
        assert!(pinned_options(PIN, &json!(["provider/model", 4]), &catalog(), &options).is_err());
        assert!(pinned_options(PIN, &listed, &catalog(), &Value::Null).is_err());
    }
}
