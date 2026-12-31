use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub(in super::super) enum DraftState {
    Pending,
    Sending,
    Uncertain,
    Admitted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(in super::super) struct Draft {
    pub(in super::super) id: String,
    pub(in super::super) title: String,
    pub(in super::super) state: DraftState,
    pub(in super::super) remote_id: Option<String>,
    pub(in super::super) target_id: Option<String>,
    pub(in super::super) first_message: Option<String>,
    pub(in super::super) zai_attempt: Option<ZaiAttempt>,
    pub(in super::super) chatgpt_attempt: Option<ChatGptAttempt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in super::super) struct ZaiAttempt {
    pub(super) key_sha256: String,
    pub(in super::super) ticket: String,
    pub(in super::super) target: String,
    pub(in super::super) binding: String,
}

impl ZaiAttempt {
    pub(super) fn key_digest(input: &str) -> String {
        Sha256::digest(input.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub(in super::super) fn matches(&self, input: &str) -> bool {
        self.key_sha256 == Self::key_digest(input)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in super::super) struct ChatGptAttempt {
    pub(in super::super) input: String,
    pub(in super::super) text: String,
    #[serde(default)]
    pub(in super::super) ticket: Option<String>,
    pub(in super::super) remote: Option<String>,
    pub(in super::super) target: String,
    pub(in super::super) boundary: Vec<String>,
    pub(in super::super) binding: String,
}

pub(super) enum Transition<'a> {
    Reserve(&'a str),
    ArmZai(&'a str, ZaiAttempt),
    ArmChatGpt(&'a str, ChatGptAttempt),
    MarkChatGptUncertain(&'a str),
    ResetBeforeClick(&'a str),
    MarkUncertain,
    /// A ChatGPT chat moved to another Herder tab after its first send.
    Retarget(&'a str),
    Confirm {
        remote: &'a str,
        message: &'a str,
        target: &'a str,
        binding: &'a str,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Record {
    pub(in super::super) id: String,
    pub(in super::super) title: String,
    pub(in super::super) state: DraftState,
    pub(in super::super) created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in super::super) remote_id: Option<String>,
    // The TS reader only accepts UUID-shaped IDs in this field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in super::super) native_input_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in super::super) native_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in super::super) target_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in super::super) target_binding: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in super::super) native_reservation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in super::super) zai_attempt: Option<ZaiAttempt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in super::super) chatgpt_attempt: Option<ChatGptAttempt>,
    // Preserve commandId, inputDigest and any extensions on read/modify/write.
    #[serde(flatten)]
    pub(in super::super) extra: serde_json::Map<String, serde_json::Value>,
}
