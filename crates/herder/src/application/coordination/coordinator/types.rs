//! Coordinator wire types.

use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub(super) enum DigestRequest {
    Presence {
        project: String,
        quiet_ms: u64,
    },
    Queue {
        project: String,
        id: String,
        text: String,
    },
    Flush {
        project: String,
        batch_id: String,
        #[serde(default)]
        send: bool,
    },
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub(super) enum WorkerRequest {
    List {
        project: String,
    },
    Update {
        project: String,
        harness: String,
        session_id: String,
        state: String,
        prs: Option<Vec<String>>,
    },
    Resolve {
        project: String,
        harness: String,
        session_id: String,
    },
    Reopen {
        project: String,
        harness: String,
        session_id: String,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Reaction {
    pub(super) project: String,
    pub(super) harness: String,
    pub(super) session_id: String,
    pub(super) message_id: String,
    pub(super) ack: Option<Ack>,
}

#[derive(Deserialize)]
pub(super) struct Ack {
    pub(super) actor: String,
    pub(super) reaction: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Source {
    pub harness: String,
    pub session_id: String,
    pub cwd: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Citation {
    #[serde(flatten)]
    pub source: Source,
    pub event_id: String,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum HumanRequest {
    Source(Source),
    Envelope { envelope: String },
}
