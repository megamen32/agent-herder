//! Whether a finished turn called a tool, from what the page or its stream saw of it.
use serde::{Deserialize, Deserializer};

/// What `read.js` (`hidden`) or `assets/chatgpt-network.js` (`invoked`) saw of the tools of one turn.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct Seen {
    /// The names of the tools the turn wrote to or heard from.
    pub calls: Vec<String>,
    /// The turn has thoughts: a reasoning model keeps its calls there.
    pub hidden: Option<bool>,
    /// The site's own word at the end of the stream (`tool_invoked`).
    #[serde(alias = "tool_invoked")]
    pub invoked: Option<bool>,
}

/// Pure: whether the turn called a tool; `None`: what was seen does not say. `functions.exec` is the model's own runner
/// around its calls: alone it only looked at the list of its tools (live 26.12.2026, Instant gave up after such a look).
pub fn called(seen: &Seen) -> Option<bool> {
    if seen.calls.iter().any(|name| !name.starts_with("functions.")) {
        return Some(true);
    }
    (seen.invoked == Some(false) || seen.hidden == Some(false)).then_some(false)
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Said {
    Known(bool),
    Seen(Seen),
}

/// A row of the page tells what it saw; a row that went through herder already carries the answer.
pub fn from_row<'de, D: Deserializer<'de>>(row: D) -> Result<Option<bool>, D::Error> {
    Ok(Option::<Said>::deserialize(row)?.and_then(|said| match said {
        Said::Known(tools) => Some(tools),
        Said::Seen(seen) => called(&seen),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn table_whether_the_turn_called_a_tool() {
        for (seen, expected) in [
            (json!({"calls": ["api_tool.call_tool"], "hidden": true}), Some(true)),
            (json!({"calls": ["functions.exec", "api_tool.call_tool"], "invoked": true}), Some(true)),
            (json!({"calls": [], "hidden": false}), Some(false)),
            (json!({"calls": ["functions.exec"], "hidden": false}), Some(false)),
            (json!({"calls": ["functions.exec"], "hidden": true}), None),
            (json!({"calls": [], "invoked": false}), Some(false)),
            (json!({"calls": ["functions.exec"], "invoked": true}), None),
            (json!({"calls": [], "invoked": null}), None),
        ] {
            assert_eq!(called(&serde_json::from_value(seen.clone()).unwrap()), expected, "{seen}");
        }
    }

    #[test]
    fn a_row_of_the_page_and_a_row_of_herder_are_both_read() {
        for (tools, expected) in [(json!({"calls": [], "hidden": false}), Some(false)), (json!(true), Some(true)), (json!(null), None)] {
            assert_eq!(from_row(tools.clone()).unwrap(), expected, "{tools}");
        }
    }
}
