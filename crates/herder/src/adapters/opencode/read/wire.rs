use super::*;

#[derive(Deserialize)]
pub(super) struct SessionListWire {
    pub(super) data: Vec<SessionWire>,
    pub(super) cursor: SessionCursorWire,
}

#[derive(Deserialize)]
pub(super) struct SessionCursorWire {
    pub(super) previous: Option<String>,
    pub(super) next: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct SessionWire {
    pub(super) id: String,
    pub(super) title: Option<String>,
    #[serde(rename = "parentID")]
    pub(super) parent_id: Option<String>,
    #[serde(rename = "projectID")]
    pub(super) project_id: String,
    pub(super) outcome: Option<String>,
    #[serde(rename = "needsPermission")]
    pub(super) needs_permission: Option<bool>,
    pub(super) model: Option<SessionModelWire>,
    pub(super) time: SessionTimeWire,
    pub(super) location: SessionLocationWire,
}

#[derive(Deserialize)]
pub(super) struct SessionModelWire {
    #[serde(rename = "providerID")]
    pub(super) provider: String,
    pub(super) id: String,
}

impl SessionModelWire {
    pub(super) fn qualified_id(self) -> Option<String> {
        let valid = |value: &str| !value.is_empty() && !value.chars().any(char::is_whitespace);
        if !valid(&self.provider) || self.provider.contains('/') || !valid(&self.id) {
            return None;
        }
        Some(format!("{}/{}", self.provider, self.id))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum SessionResponseWire {
    Direct(SessionWire),
    Wrapped { data: SessionWire },
}

#[derive(Deserialize)]
pub(super) struct SessionTimeWire {
    pub(super) created: f64,
    pub(super) updated: f64,
    pub(super) busy: Option<f64>,
    pub(super) idle: Option<f64>,
    pub(super) archived: Option<f64>,
}

#[derive(Deserialize)]
pub(super) struct SessionLocationWire {
    pub(super) directory: String,
}

/// A first native page is exhaustive only if the response explicitly ends the cursor.
pub fn message_cursor_exhausted(value: &serde_json::Value) -> bool {
    let cursor = &value["cursor"];
    cursor.get("next") == Some(&serde_json::Value::Null) && cursor["previous"].is_null()
}

#[test]
fn first_message_page_requires_an_explicit_cursor_end() {
    use serde_json::json;
    for (page, complete) in [
        (json!({}), false),
        (json!({"cursor":{}}), false),
        (json!({"cursor":{"next":"older"}}), false),
        (json!({"cursor":{"previous":"newer","next":null}}), false),
        (json!({"cursor":{"previous":null,"next":null}}), true),
    ] {
        assert_eq!(message_cursor_exhausted(&page), complete, "{page}");
    }
}

#[derive(Deserialize)]
pub(super) struct MessageListWire {
    pub(super) data: Vec<MessageWire>,
    #[serde(default)]
    pub(super) cursor: Option<SessionCursorWire>,
}

pub(super) fn parse_message_list(
    value: serde_json::Value,
    session_id: &str,
) -> Result<MessageListWire, ReadError> {
    let rows = value["data"]
        .as_array()
        .ok_or_else(|| ReadError("missing native messages".into()))?;
    if rows.iter().any(|row| {
        ["sessionID", "sessionId"].iter().any(|field| {
            row.get(*field)
                .is_some_and(|value| value.as_str() != Some(session_id))
        })
    }) {
        return Err(ReadError(
            "OpenCode returned another session's history".into(),
        ));
    }
    serde_json::from_value(value).map_err(|error| ReadError(error.to_string()))
}

#[derive(Deserialize)]
#[serde(tag = "type")]
pub(super) enum MessageWire {
    #[serde(rename = "user")]
    User {
        id: String,
        time: MessageTimeWire,
        text: String,
    },
    #[serde(rename = "assistant")]
    Assistant {
        id: String,
        #[serde(rename = "parentID")]
        parent_id: Option<String>,
        #[serde(rename = "inputMessageIDs")]
        input_message_ids: Option<Vec<String>>,
        #[serde(rename = "executionTurnID")]
        execution_turn_id: Option<String>,
        time: AssistantTimeWire,
        #[serde(default)]
        content: Vec<AssistantContentWire>,
        model: Option<SessionModelWire>,
        finish: Option<String>,
        error: Option<serde_json::Value>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
pub(super) struct MessageTimeWire {
    pub(super) created: f64,
}

#[derive(Deserialize)]
pub(super) struct AssistantTimeWire {
    pub(super) created: f64,
    pub(super) streamed: Option<f64>,
    pub(super) completed: Option<f64>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
pub(super) enum AssistantContentWire {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "tool")]
    Tool {
        state: ToolStateWire,
        time: Option<PartTimeWire>,
    },
    #[serde(rename = "reasoning")]
    Reasoning { time: Option<PartTimeWire> },
    #[serde(other)]
    Other,
}
#[derive(Deserialize)]
pub(super) struct ToolStateWire {
    pub(super) status: String,
}
#[derive(Deserialize)]
pub(super) struct PartTimeWire {
    pub(super) created: f64,
    pub(super) ran: Option<f64>,
    pub(super) completed: Option<f64>,
}
impl PartTimeWire {
    pub(super) fn latest(&self) -> f64 {
        self.completed.or(self.ran).unwrap_or(self.created)
    }
}
