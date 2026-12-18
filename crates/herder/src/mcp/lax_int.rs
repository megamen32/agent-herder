//! LLM clients send JSON numbers as strings (`"limit": "40"`). Integer input
//! fields accept both spellings; the parsed value stays a real integer.
use serde::{Deserialize, Deserializer, de};
use serde_json::{Map, Value};

/// `#[serde(deserialize_with = "lax_int")]`: keeps the field type `Option<u32>`
/// while accepting `"40"` for `40`.
pub fn lax_int<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    T: TryFrom<i128>,
    D: Deserializer<'de>,
{
    match Value::deserialize(deserializer)? {
        Value::Null => Ok(None),
        raw => parse(raw).map(Some),
    }
}

fn parse<T: TryFrom<i128>, E: de::Error>(raw: Value) -> Result<T, E> {
    let parsed: i128 = match raw {
        Value::Number(number) => number
            .as_i128()
            .ok_or_else(|| E::custom("expected an integer"))?,
        Value::String(text) => text
            .trim()
            .parse()
            .map_err(|_| E::custom("expected an integer"))?,
        _ => return Err(E::custom("expected an integer")),
    };
    T::try_from(parsed).map_err(|_| E::custom("integer out of range"))
}

/// A property the schema declares as an integer. Used as a marker only.
const INTEGER: &str = "integer";

/// Preserve small explicit integer ranges in their string spelling too. Larger
/// or open ranges retain the existing widening rule; no generic range parser is
/// introduced for unrelated tool properties.
fn integer_string_pattern(number: &Map<String, Value>) -> String {
    let bounds = number
        .get("minimum")
        .and_then(Value::as_i64)
        .zip(number.get("maximum").and_then(Value::as_i64));
    if let Some((minimum, maximum)) = bounds
        && maximum
            .checked_sub(minimum)
            .is_some_and(|span| (0..=64).contains(&span))
    {
        let alternatives = (minimum..=maximum)
            .map(|value| {
                if value == 0 {
                    "-?0+".to_owned()
                } else if value < 0 {
                    format!("-0*{}", value.unsigned_abs())
                } else {
                    format!("0*{value}")
                }
            })
            .collect::<Vec<_>>();
        return format!("^(?:{})$", alternatives.join("|"));
    }
    "^-?\\d+$".into()
}

/// Widens every integer *property* of a tool schema so a client-side validator
/// lets `"40"` through to the server, which rewrites it with
/// [`coerce_integer_strings`] before parsing.
pub fn widen_integers(schema: &mut Value) {
    fn properties(node: &mut Value) {
        match node {
            Value::Object(map) => {
                if let Some(Value::Object(properties)) = map.get_mut("properties") {
                    for property in properties.values_mut().filter_map(Value::as_object_mut) {
                        if property.get("type").and_then(Value::as_str) == Some(INTEGER) {
                            let number = property.clone();
                            let text = Map::from_iter([
                                ("type".to_owned(), Value::String("string".into())),
                                (
                                    "pattern".to_owned(),
                                    Value::String(integer_string_pattern(&number)),
                                ),
                            ]);
                            property.clear();
                            property.insert(
                                "anyOf".into(),
                                Value::Array(vec![Value::Object(number), Value::Object(text)]),
                            );
                        }
                    }
                }
                for child in map.values_mut() {
                    properties(child);
                }
            }
            Value::Array(items) => items.iter_mut().for_each(properties),
            _ => (),
        }
    }
    properties(schema);
}

/// Names of every integer property declared anywhere in `schema`, including
/// nested objects and `oneOf` branches.
pub fn integer_properties(schema: &Value) -> Vec<&str> {
    fn visit<'a>(node: &'a Value, out: &mut Vec<&'a str>) {
        match node {
            Value::Object(map) => {
                if let Some(Value::Object(properties)) = map.get("properties") {
                    for (name, property) in properties {
                        let integer = match property.get("anyOf").and_then(Value::as_array) {
                            Some(branches) => branches.iter().any(|branch| {
                                branch.get("type").and_then(Value::as_str) == Some(INTEGER)
                            }),
                            None => property.get("type").and_then(Value::as_str) == Some(INTEGER),
                        };
                        if integer {
                            out.push(name);
                        }
                    }
                }
                for child in map.values() {
                    visit(child, out);
                }
            }
            Value::Array(items) => items.iter().for_each(|child| visit(child, out)),
            _ => (),
        }
    }
    let mut names = Vec::new();
    visit(schema, &mut names);
    names.sort_unstable();
    names.dedup();
    names
}

/// Rewrites the integer properties of `input` a client spelled as decimal
/// strings into JSON numbers, following the tool's own `schema`. String
/// properties are never touched: a numeric-looking `sessionId`, `message`
/// or `query` keeps its exact value.
pub fn coerce_integer_strings(schema: &Value, input: &mut Value) {
    let names = integer_properties(schema);
    let Value::Object(map) = input else {
        return;
    };
    for name in names {
        let Some(Value::String(text)) = map.get(name) else {
            continue;
        };
        let trimmed = text.trim();
        let digits = !trimmed.is_empty()
            && trimmed
                .strip_prefix('-')
                .unwrap_or(trimmed)
                .bytes()
                .all(|b| b.is_ascii_digit());
        let Ok(number) = trimmed.parse::<i128>() else {
            continue;
        };
        if digits && let Some(number) = serde_json::Number::from_i128(number) {
            map.insert(name.to_owned(), Value::Number(number));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bounded_integer_strings_advertise_the_same_numeric_limits() {
        for (minimum, maximum, accepted, rejected) in [
            (
                1,
                20,
                vec!["1", "20", "00020"],
                vec!["0", "21", "-1", "200", "x"],
            ),
            (
                0,
                3,
                vec!["0", "3", "-0", "0003"],
                vec!["4", "-1", "30", "x"],
            ),
        ] {
            let mut schema = json!({"properties":{"limit":{"type":"integer","minimum":minimum,"maximum":maximum}}});
            widen_integers(&mut schema);
            let branch = &schema["properties"]["limit"]["anyOf"][1];
            let pattern = regex::Regex::new(branch["pattern"].as_str().unwrap()).unwrap();
            for value in accepted {
                assert!(pattern.is_match(value), "{minimum}..={maximum}: {value}");
                let mut input = json!({"limit":value});
                coerce_integer_strings(&schema, &mut input);
                assert!((minimum..=maximum).contains(&input["limit"].as_i64().unwrap()));
            }
            for value in rejected {
                assert!(!pattern.is_match(value), "{minimum}..={maximum}: {value}");
            }
        }
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Probe {
        #[serde(default, deserialize_with = "lax_int")]
        limit: Option<u32>,
        #[serde(default, deserialize_with = "lax_int")]
        max_tokens: Option<u64>,
    }

    #[test]
    fn accepts_integer_or_string_and_rejects_garbage() {
        for raw in [
            r#"{"limit":40}"#,
            r#"{"limit":"40"}"#,
            r#"{"limit":" 40 "}"#,
        ] {
            let parsed: Probe = serde_json::from_str(raw).unwrap_or_else(|e| panic!("{raw}: {e}"));
            assert_eq!(parsed.limit, Some(40), "{raw}");
        }
        for raw in [
            r#"{"limit":"abc"}"#,
            r#"{"limit":4294967296}"#,
            r#"{"limit":1.5}"#,
            r#"{"limit":true}"#,
        ] {
            assert!(serde_json::from_str::<Probe>(raw).is_err(), "{raw}");
        }
        let parsed: Probe = serde_json::from_str(r#"{}"#).unwrap();
        assert_eq!((parsed.limit, parsed.max_tokens), (None, None));
        let parsed: Probe = serde_json::from_str(r#"{"limit":null}"#).unwrap();
        assert_eq!(parsed.limit, None);
        let parsed: Probe = serde_json::from_str(r#"{"maxTokens":"7"}"#).unwrap();
        assert_eq!(parsed.max_tokens, Some(7));
    }

    #[test]
    fn widens_only_integer_properties_and_coerces_only_those() {
        let mut schema = serde_json::json!({
            "type": "object",
            "properties": {
                "limit": {"type": "integer", "minimum": 0, "format": "uint32"},
                "sessionId": {"type": "string"},
                "query": {"type": "string"},
                "nested": {"type": "object", "properties": {"maxTokens": {"type": "integer"}}},
                "items": {"type": "array", "items": {"type": "integer"}},
            },
            "required": ["sessionId"]
        });
        widen_integers(&mut schema);
        let limit = &schema["properties"]["limit"];
        assert_eq!(limit["anyOf"][0]["type"], "integer");
        assert_eq!(limit["anyOf"][0]["minimum"], 0);
        assert_eq!(
            limit["anyOf"][1],
            json!({"type": "string", "pattern": "^-?\\d+$"})
        );
        assert!(limit.get("type").is_none(), "{limit}");
        assert_eq!(
            schema["properties"]["nested"]["properties"]["maxTokens"]["anyOf"][1]["type"],
            "string"
        );
        // Non-properties and string properties keep their exact shape.
        assert_eq!(schema["properties"]["sessionId"], json!({"type": "string"}));
        assert_eq!(
            schema["properties"]["items"]["items"],
            json!({"type": "integer"})
        );
        assert_eq!(schema["required"], json!(["sessionId"]));

        let mut input = serde_json::json!({
            "limit": "40", "maxTokens": " -7 ",
            "sessionId": "123456", "query": "2026", "items": ["3"]
        });
        coerce_integer_strings(&schema, &mut input);
        assert_eq!(input["limit"], 40);
        assert_eq!(input["maxTokens"], -7);
        assert_eq!(input["sessionId"], "123456");
        assert_eq!(input["query"], "2026");
        assert_eq!(input["items"], json!(["3"]));
    }

    #[test]
    fn leaves_a_non_numeric_string_for_the_typed_parser_to_reject() {
        let schema = serde_json::json!({"properties": {"limit": {"type": "integer"}}});
        let mut input = serde_json::json!({"limit": "abc"});
        coerce_integer_strings(&schema, &mut input);
        assert_eq!(input["limit"], "abc");
    }
}
