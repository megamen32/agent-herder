use super::*;

/// An advertised working location. This declaration does not acquire filesystem
/// ownership, change the delivery route, or prove the caller's session identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SessionWorkspace {
    pub node_ref: String,
    pub path: String,
    pub project_ref: Option<String>,
    pub purpose: Option<String>,
}

pub(super) fn session_search_limit() -> u32 {
    5
}

pub(super) fn session_search_around() -> u32 {
    1
}

pub(super) fn bounded_search_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    let value = u32::deserialize(deserializer)?;
    if (1..=20).contains(&value) {
        Ok(value)
    } else {
        Err(serde::de::Error::custom("limit must be between 1 and 20"))
    }
}

pub(super) fn bounded_search_around<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<u32, D::Error> {
    let value = u32::deserialize(deserializer)?;
    if value <= 3 {
        Ok(value)
    } else {
        Err(serde::de::Error::custom("around must be between 0 and 3"))
    }
}

fn bounded_last<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Option<usize>, D::Error> {
    let value = Option::<usize>::deserialize(deserializer)?;
    if value.is_none_or(|n| (1..=200).contains(&n)) { Ok(value) }
    else { Err(serde::de::Error::custom("last must be between 1 and 200")) }
}

actions!(Session {
    Status {session_ref:String, #[serde(default, skip_serializing_if = "Option::is_none")] include_limit:Option<bool>},
    WatchSnapshot {session_ref:String},
    Resolve { harness: String, native_session_id: String, node_ref: Option<String> },
    Archive { session_ref: String, request_key: String },
    Unarchive { session_ref: String, request_key: String },
    Recent { session_ref: String, cursor: Option<String> },
    Context { session_ref: Option<String> },
    Messages { session_ref: String, cursor: Option<String>,
        #[serde(default, deserialize_with = "bounded_last", skip_serializing_if = "Option::is_none")]
        #[schemars(range(min = 1, max = 200))] last: Option<usize>,
    },
    Search {
        session_ref: String,
        query: String,
        #[serde(default = "session_search_limit", deserialize_with = "bounded_search_limit")]
        #[schemars(range(min = 1, max = 20))]
        limit: u32,
        #[serde(default = "session_search_around", deserialize_with = "bounded_search_around")]
        #[schemars(range(min = 0, max = 3))]
        around: u32,
    },
    LastAssistant { session_ref: String },
    Attachment { session_ref: String, message_id: String, attachment_id: String },
    Register { instance_ref: String, native_session_id: String, workspace: Option<SessionWorkspace>, request_key: String, cloud_completion: Option<crate::application::claude_web_parent::CloudCompletion> },
    Workspace { session_ref: String, workspace: Option<SessionWorkspace>, request_key: String },
    // An archive pass must not call the ordinary browser history path.
    #[serde(skip)]
    #[schemars(skip)]
    ObserveForArchive { session_ref: String },
    // Internal panel ingress only; no serialized action or public schema.
    #[serde(skip)]
    #[schemars(skip)]
    PermissionStateForPanel { session_ref: String, instance_ref: String, host_id: String, harness: String, native_session_id: String },
    #[serde(skip)]
    #[schemars(skip)]
    PermissionReplyForPanel { session_ref: String, instance_ref: String, host_id: String, harness: String, native_session_id: String, permission_id: String, decision: Option<String>, detail_hash: Option<String> },
    #[serde(skip)]
    #[schemars(skip)]
    RenameForPanel { session_ref: String, instance_ref: String, host_id: String, harness: String, native_session_id: String, operation_id: Option<String>, expected_prior_title: Option<String>, title: Option<String>, prior_unknown_acknowledged: bool },
    QueueGet { #[serde(rename = "hostId")] host_id: String, harness: String, #[serde(rename = "sessionId")] session_id: String },
    QueueResume { #[serde(rename = "hostId")] host_id: String, harness: String, #[serde(rename = "sessionId")] session_id: String, #[serde(rename = "inputId")] input_id: String, #[serde(rename = "expectedRevision")] expected_revision: u64 },
});
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Create {
    Named {
        instance_ref: String,
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        recover_only: bool,
        cwd: String,
        model: Option<String>,
        #[serde(rename = "reasoningEffort")]
        reasoning_effort: Option<String>,
        #[serde(rename = "serviceTier")]
        service_tier: Option<String>,
    },
    Create {
        /// Session reference of the room in which to start a reply chain.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        /// Notify the authenticated parent after a terminal turn, or opt out with "none".
        on_complete: Option<OnComplete>,
        sender: Option<DeliveryPeer>,
        settings: Option<crate::domain::turn_settings::TurnSettings>,
        instance_ref: String,
        #[serde(alias = "cwd")]
        project_ref: Option<String>,
        model: Option<String>,
        #[serde(rename = "reasoningEffort")]
        reasoning_effort: Option<String>,
        #[serde(rename = "serviceTier")]
        service_tier: Option<String>,
        prompt: String,
        attachments: Option<Vec<InlineAttachment>>,
        request_key: String,
    },
    Cloud {
        repo: Option<String>,
        host: Option<String>,
        path: Option<String>,
        mode: Option<String>,
        #[serde(rename = "envId")]
        env_id: Option<String>,
        account: Option<String>,
        branch: Option<String>,
        attempts: Option<u8>,
        prompt: String,
        name: String,
        sender: DeliveryPeer,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OnComplete {
    NotifyParent,
    None,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryMode {
    Current,
    Queue,
    Start,
}
actions!(Deliver {
    Receipt { session_ref: String, request_key: String, #[serde(skip)] reconcile: bool },
    Session { settings: Option<crate::domain::turn_settings::TurnSettings>, session_ref: String, message: String, attachments: Option<Vec<InlineAttachment>>, mode: DeliveryMode, request_key: String, sender: Option<DeliveryPeer>, #[serde(default, skip_serializing_if = "Option::is_none")] expected_turn: Option<String> },
    ReplyTo { reply_to: String, message: String, mode: DeliveryMode, request_key: String },
    Envelope { settings: Option<crate::domain::turn_settings::TurnSettings>, target: DeliveryPeer, sender: DeliveryPeer, input_id: String, message: String, attachments: Option<Vec<InlineAttachment>> },
});
actions!(Resume { Resume { session_ref: String, request_key: String } });
actions!(Stop { Stop { session_ref: String, request_key: String, #[serde(default, skip_serializing_if = "Option::is_none")] expected_delivery_key: Option<String> } });
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Watch {
    Pin {
        list: Option<String>,
        target: Option<DeliveryPeer>,
        session_id: Option<String>,
        goal: String,
        note: Option<String>,
    },
    Unpin {
        list: Option<String>,
        target: DeliveryPeer,
    },
    List {
        scope: Option<String>,
        list: Option<String>,
    },
    Status {
        scope: Option<String>,
        list: Option<String>,
        stalled_minutes: Option<u32>,
    },
    MarkReported {
        scope: Option<String>,
        list: Option<String>,
        targets: Option<Vec<DeliveryPeer>>,
    },
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum SearchMode {
    Exact,
    Semantic,
    #[default]
    Hybrid,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct IndexedSearch {
    pub query: String,
    pub project: Option<String>,
    pub harnesses: Option<Vec<String>>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub limit: Option<usize>,
    #[serde(default)]
    pub mode: SearchMode,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Search {
    Search {
        query: String,
        project_ref: Option<String>,
        cursor: Option<String>,
    },
    Indexed(IndexedSearch),
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    Common,
    Native,
    ClaudeProject,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExportOptions {
    pub host_id: Option<String>,
    pub query: Option<String>,
    pub max_tokens: Option<usize>,
    #[serde(default)]
    pub inline: bool,
    #[serde(skip)]
    pub observation_only: bool,
    pub output_dir: Option<String>,
    pub document: Option<serde_json::Value>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Export {
    Export {
        #[serde(alias = "sessionId", alias = "link")]
        session_ref: String,
        #[serde(default = "native_format")]
        format: ExportFormat,
        #[serde(flatten)]
        options: ExportOptions,
    },
}
impl Request {
    /// Share native source access and its ACLs. The public export always archives.
    pub fn into_owner_read(self) -> Self {
        if let Self::Session(
            Session::WatchSnapshot { session_ref } | Session::Status { session_ref, include_limit: None | Some(false) },
        ) = self
        {
            Self::Export(Export::Export {
                session_ref,
                format: ExportFormat::Native,
                options: ExportOptions {
                    observation_only: true,
                    ..Default::default()
                },
            })
        } else {
            self
        }
    }
}

pub(super) fn native_format() -> ExportFormat {
    ExportFormat::Native
}

pub(super) fn export_schema(mut schema: serde_json::Value) -> serde_json::Value {
    let branches = schema["oneOf"]
        .as_array_mut()
        .expect("tagged export schema");
    let mut addressed = branches[0].clone();
    let properties = addressed["properties"].as_object_mut().unwrap();
    properties.remove("action");
    let id = properties.remove("session_ref").unwrap();
    properties.insert("sessionId".into(), id);
    addressed["required"] = serde_json::json!(["sessionId"]);
    branches.push(addressed);
    schema
}
