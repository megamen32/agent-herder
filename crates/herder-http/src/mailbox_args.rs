//! Portable mailbox request decoding, with no storage, owner lookup or effect.
//! This parses input only; a parsed request has no authority.

use serde_json::Value;
use std::collections::BTreeMap;

pub type Params = BTreeMap<String, String>;

/// Body parameters win over the query; JSON and form bodies are both fine.
pub fn merge(mut query: Params, form: bool, body: &[u8]) -> Option<Params> {
    if body.is_empty() {
        return Some(query);
    }
    if form {
        let url =
            reqwest::Url::parse(&format!("http://x/?{}", std::str::from_utf8(body).ok()?)).ok()?;
        query.extend(url.query_pairs().into_owned());
        return Some(query);
    }
    let Value::Object(fields) = serde_json::from_slice(body).ok()? else {
        return None;
    };
    for (name, value) in fields {
        let text = match value {
            Value::Null => continue,
            Value::String(text) => text,
            Value::Array(items) => items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(","),
            other => other.to_string(),
        };
        query.insert(name, text);
    }
    Some(query)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn body_forms_mean_the_same() {
        let query = Params::from([("from".into(), "a".into())]);
        let json = merge(
            query.clone(),
            false,
            br#"{"text":"x y","to":["b","c"],"replyTo":2}"#,
        )
        .unwrap();
        let form = merge(query.clone(), true, b"text=x+y&to=b%2Cc&replyTo=2").unwrap();
        assert_eq!(json, form);
        assert_eq!(json["to"], "b,c");
        assert_eq!(merge(query.clone(), false, b"").unwrap(), query);
        assert_eq!(merge(query, false, b"[1]"), None);
    }

    #[test]
    fn body_override_and_empty_or_invalid_values_keep_existing_contract() {
        let query = Params::from([("text".into(), "old".into()), ("from".into(), "owner".into())]);
        let result = merge(query.clone(), false, br#"{"text":"new","from":null,"to":["one","two"]}"#).unwrap();
        assert_eq!(result["text"], "new");
        assert_eq!(result["from"], "owner");
        assert_eq!(result["to"], "one,two");
        assert_eq!(merge(query, false, b"not json"), None);
    }
}
