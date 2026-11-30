use super::CodexReader;
use crate::application::models::{MODEL_TIMEOUT, ObservedModel};
use serde_json::{Value, json};
use std::{collections::HashSet, time::Instant};

impl CodexReader {
    pub fn observed_models(&mut self) -> Option<Vec<ObservedModel>> {
        let deadline = Instant::now() + MODEL_TIMEOUT;
        if self.connection.unavailable() {
            self.reopen_with_deadline(Some(deadline)).ok()?;
        }
        pages(|cursor| {
            self.connection
                .request(
                    "model/list",
                    json!({"limit":100,"includeHidden":false,"cursor":cursor}),
                    deadline.checked_duration_since(Instant::now())?,
                )
                .ok()
        })
    }
}

fn pages(mut request: impl FnMut(Option<&str>) -> Option<Value>) -> Option<Vec<ObservedModel>> {
    let mut rows = Vec::new();
    let mut seen = HashSet::new();
    let mut cursor = None;
    loop {
        let page = request(cursor.as_deref())?;
        for row in page["data"].as_array()? {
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
            Value::Null => return Some(rows),
            Value::String(next) if next.is_empty() => return Some(rows),
            Value::String(next) if seen.insert(next.clone()) => cursor = Some(next.clone()),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn model_pages_preserve_native_ids_and_reject_cycles() {
        let result = pages(|cursor| Some(match cursor {
            None => json!({"data":[{"model":"preferred","isDefault":true},{"model":"off","hidden":true}],"nextCursor":"page2"}),
            Some("page2") => json!({"data":[{"id":"second","contextWindow":123}],"nextCursor":null}),
            _ => panic!("unexpected cursor"),
        })).unwrap();
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].id, "preferred");
        assert!(result[0].is_default);
        assert_eq!(result[1].context_tokens, Some(123));
        assert!(pages(|_| Some(json!({"data":[],"nextCursor":"loop"}))).is_none());
    }
}
