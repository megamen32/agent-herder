use super::CodexReader;
use crate::application::models::{MODEL_TIMEOUT, ObservedModel};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};

const CATALOG_DEADLINE: &str = "model catalog deadline elapsed";

impl CodexReader {
    /// Router entries share model/list with the native OpenAI families.
    pub fn native_model(id: &str) -> bool {
        !id.contains('/') && (id.starts_with("gpt-") || id.starts_with("codex-")
            || matches!(id.split('-').next(), Some("o1" | "o3" | "o4")))
    }

    /// The instance catalog, or the reason it could not be read.
    pub fn observed_models(&mut self) -> Result<Vec<ObservedModel>, String> {
        let deadline = Instant::now() + MODEL_TIMEOUT;
        if self.connection.unavailable() {
            self.reopen_with_deadline(Some(deadline))
                .map_err(|error| format!("Codex catalog reader could not be reopened: {error}"))?;
        }
        pages(|cursor| {
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or_else(|| CATALOG_DEADLINE.to_owned())?;
            self.connection
                .request(
                    "model/list",
                    json!({"limit":100,"includeHidden":false,"cursor":cursor}),
                    remaining,
                )
                .map_err(|error| format!("model/list failed: {error}"))
        })
    }
}

fn pages(
    mut request: impl FnMut(Option<&str>) -> Result<Value, String>,
) -> Result<Vec<ObservedModel>, String> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = None;
    loop {
        let page = request(cursor.as_deref())?;
        for row in page["data"]
            .as_array()
            .ok_or_else(|| "model/list page has no data array".to_owned())?
        {
            if row["hidden"] == true {
                continue;
            }
            if let Some(id) = row["model"]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .or(row["id"].as_str())
            {
                let mut model = ObservedModel::new(id);
                model.is_default = row["isDefault"] == true;
                model.context_tokens = row["contextWindow"].as_u64();
                model.output_tokens = row["maxOutputTokens"].as_u64();
                rows.push(model);
            }
        }
        match &page["nextCursor"] {
            Value::Null => return Ok(rows),
            Value::String(next) if next.is_empty() => return Ok(rows),
            Value::String(next) if seen.insert(next.clone()) => cursor = Some(next.clone()),
            _ => return Err("model/list returned a repeated or invalid page cursor".to_owned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn router_ids_stay_out_of_native_selection() {
        assert!(CodexReader::native_model("gpt-6.2-astra"));
        assert!(!CodexReader::native_model("router/gpt-6.2-astra"));
        assert!(!CodexReader::native_model("other"));
    }
    #[test]
    fn model_pages_preserve_native_ids_and_reject_cycles() {
        let result = pages(|cursor| Ok(match cursor {
            None => json!({"data":[{"model":"preferred","isDefault":true},{"model":"off","hidden":true}],"nextCursor":"page2"}),
            Some("page2") => json!({"data":[{"id":"second","contextWindow":123}],"nextCursor":null}),
            _ => panic!("unexpected cursor"),
        })).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].id, "preferred");
        assert!(result[0].is_default);
        assert_eq!(result[1].context_tokens, Some(123));
        assert!(pages(|_| Ok(json!({"data":[],"nextCursor":"loop"}))).is_err());
        assert!(pages(|_| Ok(json!({"nextCursor":"loop"}))).is_err());
        assert_eq!(
            pages(|_| Err("model/list failed: offline".into())).unwrap_err(),
            "model/list failed: offline"
        );
    }
}
