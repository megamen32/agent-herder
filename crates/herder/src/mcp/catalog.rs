//! Strict v1 tool catalog and typed input dispatch. No operation is executed here.
use crate::domain::attachment::InlineAttachment;
use crate::domain::resource::{Attachment, ResourceKind, ResourceRef, ResourceScope};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The public cross-host delivery identity. The sender is attribution only;
/// the owner path rechecks the target against its trusted profile and ACL.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeliveryPeer {
    pub host_id: String,
    pub harness: String,
    pub native_session_id: String,
}

/// Exact public delivery envelope. input_id is the durable idempotency key
/// when this envelope is mapped to the existing action-based delivery path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeliveryEnvelope {
    pub settings: Option<crate::domain::turn_settings::TurnSettings>,
    pub target: DeliveryPeer,
    pub sender: DeliveryPeer,
    pub input_id: String,
    pub message: String,
    pub attachments: Option<Vec<InlineAttachment>>,
}

fn delivery_schema(mut schema: serde_json::Value) -> serde_json::Value {
    if let Some(branches) = schema
        .get_mut("oneOf")
        .and_then(serde_json::Value::as_array_mut)
    {
        branches.retain(|branch| {
            branch["properties"]["action"]["const"] != serde_json::Value::String("envelope".into())
        });
        branches.push(
            serde_json::to_value(schemars::schema_for!(DeliveryEnvelope))
                .expect("schema serializes"),
        );
    }
    schema
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobList {
    #[serde(rename = "instance_ref", skip_serializing_if = "Option::is_none")]
    pub instance_ref: Option<String>,
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobGet {
    #[serde(rename = "instance_ref", skip_serializing_if = "Option::is_none")]
    pub instance_ref: Option<String>,
    pub job_id: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct JobCancel {
    #[serde(rename = "instance_ref", skip_serializing_if = "Option::is_none")]
    pub instance_ref: Option<String>,
    pub job_id: String,
}

pub const COORDINATION_TOOLS: &[&str] = &[
    "coordination_note",
    "coordination_note_create",
    "coordination_note_list",
    "coordination_note_get",
    "coordination_note_update",
    "coordination_note_delete",
    "coordination_ownership_read",
    "coordination_ownership_claim",
    "coordination_ownership_answer",
    "project_memory",
    "worker",
    "message_reaction",
    "human_messages",
    "project_digest",
    "project_integration",
];

fn object_input_schema(mut schema: serde_json::Value) -> serde_json::Value {
    if let Some(object) = schema.as_object_mut() {
        object
            .entry("type")
            .or_insert_with(|| serde_json::Value::String("object".into()));
    }
    schema
}

pub fn coordination_is_read(name: &str, args: &serde_json::Value) -> bool {
    match name {
        "coordination_note_get" | "coordination_note_list" | "human_messages" => true,
        "coordination_note" => matches!(args["action"].as_str(), Some("list" | "get")),
        "project_memory" => args["action"] == "read",
        "worker" => args["action"] == "list",
        "project_integration" => matches!(args["action"].as_str(), Some("status" | "inventory")),
        "message_reaction" => args.get("ack").is_none(),
        _ => false,
    }
}

// Discovery and input dispatch both come from this declaration. Dispatch only
// parses and classifies requests; it never executes an operation.
macro_rules! catalog {
    ($( $name:literal => $variant:ident($ty:ty) { read: [$($read:literal),* $(,)?], mutate: [$($write:literal),* $(,)?] } ),* $(,)?) => {
        const CORE_TOOL_COUNT: usize = [$($name),*, "agent_herder_search"].len();
        pub const TOOL_NAMES: [&str; CORE_TOOL_COUNT + COORDINATION_TOOLS.len()] = {
            let core = [$($name),*, "agent_herder_search"];
            let mut names = [""; CORE_TOOL_COUNT + COORDINATION_TOOLS.len()];
            let mut index = 0;
            while index < core.len() {
                names[index] = core[index];
                index += 1;
            }
            while index < names.len() {
                names[index] = COORDINATION_TOOLS[index - core.len()];
                index += 1;
            }
            names
        };
        #[derive(Debug, Clone, PartialEq)]
        pub enum Request { $($variant($ty)),*, Coordination { name: &'static str, arguments: serde_json::Value } }
        pub fn discovery() -> Vec<ToolDefinition> {
            let mut tools = vec![$(ToolDefinition { name: $name, input_schema: {
                let schema = serde_json::to_value(schemars::schema_for!($ty)).expect("schema serializes");
                let schema = if $name == "deliver" { delivery_schema(schema) } else if $name == "export" { export_schema(schema) } else { schema };
                object_input_schema(schema)
            } }),*];
            // LLM clients send integers as strings; the server parses both.
            for tool in &mut tools { crate::mcp::lax_int::widen_integers(&mut tool.input_schema); }
            tools.push(ToolDefinition { name: "agent_herder_search", input_schema: object_input_schema(serde_json::to_value(schemars::schema_for!(IndexedSearch)).expect("schema serializes")) });
            tools.extend(COORDINATION_TOOLS.iter().map(|&name| ToolDefinition {
                name, input_schema: serde_json::json!({"type":"object"}),
            }));
            tools
        }
        pub fn dispatch(name: &str, input: serde_json::Value) -> Result<Dispatched, DispatchError> {
            if name == "deliver"
                && input.get("action").is_none()
                && ["target", "sender", "inputId", "message"].iter().any(|key| input.get(*key).is_some())
            {
                let envelope = serde_json::from_value::<DeliveryEnvelope>(input)
                    .map_err(DispatchError::InvalidInput)?;
                return Ok(Dispatched {
                    request: Request::Deliver(Deliver::Envelope {
                        settings: envelope.settings,
                        target: envelope.target,
                        sender: envelope.sender,
                        input_id: envelope.input_id,
                        message: envelope.message,
                        attachments: envelope.attachments,
                    }),
                    access: Access::Mutate,
                });
            }
            if let Some(&name) = COORDINATION_TOOLS.iter().find(|&&tool| tool == name) {
                if !input.is_object() {
                    return Err(DispatchError::UnclassifiedAction);
                }
                let access = if coordination_is_read(name, &input) { Access::Read } else { Access::Mutate };
                return Ok(Dispatched { request: Request::Coordination { name, arguments: input }, access });
            }
            let mut input = input;
            if name == "agent_herder_search" || (name == "search" && input.get("scope").and_then(|s| s.as_str()) == Some("indexed")) {
                let fields = input.as_object_mut().ok_or(DispatchError::UnclassifiedAction)?;
                fields.remove("scope");
                let filters = serde_json::from_value(input).map_err(DispatchError::InvalidInput)?;
                return Ok(Dispatched { request: Request::Search(Search::Indexed(filters)), access: Access::Read });
            }
            let name = match name {
                "session_queue" => {
                    if input.get("action").is_none() || !input.is_object() { return Err(DispatchError::UnclassifiedAction); }
                    input["action"] = serde_json::json!(if input["action"] == "get" {"queue_get"} else if input["action"] == "resume" {"queue_resume"} else {return Err(DispatchError::UnclassifiedAction)});
                    "session"
                }
                "session_queue_processing_get" | "session_queue_processing_resume" => {
                    if input.get("action").is_some() || !input.is_object() { return Err(DispatchError::UnclassifiedAction); }
                    input["action"] = serde_json::json!(if name.ends_with("_get") {"get"} else {"resume"});
                    "session"
                }
                other => other,
            };
            if name == "export" && input.get("sessionId").is_some() && input.get("action").is_none() { input["action"] = serde_json::json!("export"); }
            if name == "search" && input["action"] == "search" && input.get("mode").is_some() {
                input["action"] = serde_json::json!("indexed");
                if let Some(project) = input.as_object_mut().unwrap().remove("project_ref") { input["project"] = project; }
            }
            let action = match name {
                "job_list" => Some("list"),
                "job_get" => Some("get"),
                "job_cancel" => Some("cancel"),
                _ => input.get("action").and_then(|v| v.as_str()),
            }.map(str::to_owned);
            match name {
                $($name => {
                    // LLM clients spell integers as strings; rewrite exactly the
                    // properties this tool's advertised schema declares as integers.
                    let mut schema = serde_json::to_value(schemars::schema_for!($ty)).expect("schema serializes");
                    schema = if $name == "deliver" { delivery_schema(schema) } else if $name == "export" { export_schema(schema) } else { schema };
                    crate::mcp::lax_int::widen_integers(&mut schema);
                    let mut input = input;
                    crate::mcp::lax_int::coerce_integer_strings(&schema, &mut input);
                    let request = serde_json::from_value::<$ty>(input)
                        .map(Request::$variant).map_err(DispatchError::InvalidInput)?;
                    let access = match action.as_deref() {
                        $(Some($read) => Access::Read,)*
                        $(Some($write) => Access::Mutate,)*
                        _ => return Err(DispatchError::UnclassifiedAction),
                    };
                    Ok(Dispatched { request, access })
                }),*,
                _ => Err(DispatchError::UnknownTool),
            }
        }
    };
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: &'static str,
    pub input_schema: serde_json::Value,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Mutate,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Dispatched {
    pub request: Request,
    pub access: Access,
}
#[derive(Debug)]
pub enum DispatchError {
    UnknownTool,
    InvalidInput(serde_json::Error),
    UnclassifiedAction,
}

catalog! {
    "discover" => Discover(Discover) { read: ["nodes", "instances", "models", "projects", "model_quotas"], mutate: [] },
    "sessions" => Sessions(Sessions) { read: ["list", "inventory"], mutate: [] },
    "session" => Session(Session) { read: ["recent", "context", "messages", "attachment", "resolve", "watch_snapshot", "status", "queue_get"], mutate: ["archive", "unarchive", "register", "workspace", "queue_resume"] },
    "create" => Create(Create) { read: [], mutate: ["create","named","cloud"] },
    "deliver" => Deliver(Deliver) { read: ["receipt"], mutate: ["session", "reply_to"] },
    "resume" => Resume(Resume) { read: [], mutate: ["resume"] },
    "stop" => Stop(Stop) { read: [], mutate: ["stop"] },
    "search" => Search(Search) { read: ["search","indexed"], mutate: [] },
    "watch" => Watch(Watch) { read: ["list","status"], mutate: ["pin","unpin","mark_reported"] },
    "export" => Export(Export) { read: ["export"], mutate: [] },
    "automation" => Automation(Automation) { read: ["list", "get", "wait_status"], mutate: ["create", "update", "pause", "delete", "reconcile", "reconcile_process", "cancel_execution"] },
    "workflow" => Workflow(Workflow) { read: ["list", "get", "status"], mutate: ["save", "run", "cancel", "trigger"] },
    "workflow_block" => Block(Block) { read: ["list", "get"], mutate: ["save"] },
    "wait" => Wait(Wait) { read: ["await"], mutate: ["register"] },
    "resource" => Resource(Resource) { read: ["list", "get", "status"], mutate: ["register", "update", "claim", "renew", "release", "declare", "bind", "acquire", "heartbeat", "lease_release", "cancel"] },
    "configure" => Configure(Configure) { read: ["get"], mutate: ["set","set_session"] },
    "permission" => Permission(Permission) { read: ["get"], mutate: ["respond"] },
    "accounts" => Accounts(Accounts) { read: ["list"], mutate: [] },
    "human_request" => HumanRequest(HumanRequest) { read: ["get"], mutate: ["create", "resolve", "resolve_interactive"] },
    "job_list" => JobList(JobList) { read: ["list"], mutate: [] },
    "job_get" => JobGet(JobGet) { read: ["get"], mutate: [] },
    "job_cancel" => JobCancel(JobCancel) { read: [], mutate: ["cancel"] },
}

// Schema mirrors for domain types owned outside the MCP module. Serde remains
// the dispatch authority; conformance tests cover the mirrored representations.
#[allow(dead_code)]
mod domain_schema {
    use schemars::JsonSchema;
    #[derive(JsonSchema)]
    #[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
    pub enum Scope {
        Global,
        Project { project_ref: String },
        Node { node_ref: String },
    }
    #[derive(JsonSchema)]
    #[serde(
        tag = "type",
        content = "name",
        rename_all = "snake_case",
        deny_unknown_fields
    )]
    pub enum Kind {
        Workspace,
        Deployment,
        Device,
        Plan,
        Other(String),
    }
    #[derive(JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum Availability {
        Available,
        Unavailable,
        Unknown,
    }
    #[derive(JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Attachment {
        node_ref: String,
        route_ref: Option<String>,
        availability: Availability,
        observed_at: String,
    }
}
macro_rules! schema_as {
    ($actual:ty => $mirror:ty) => {
        impl schemars::JsonSchema for $actual {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                <$mirror as schemars::JsonSchema>::schema_name()
            }
            fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
                <$mirror as schemars::JsonSchema>::json_schema(generator)
            }
        }
    };
}
schema_as!(ResourceRef => String);
schema_as!(ResourceScope => domain_schema::Scope);
schema_as!(ResourceKind => domain_schema::Kind);
schema_as!(Attachment => domain_schema::Attachment);

macro_rules! actions {
    ($name:ident { $($variant:ident $( { $($(#[$field_meta:meta])* $field:ident : $ty:ty),* $(,)? } )?),* $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
        pub enum $name { $($variant $( { $($(#[$field_meta])* $field: $ty),* } )?),* }
    };
}

actions!(Discover {
    ModelQuotas {},
    Nodes {},
    Instances { node_ref: Option<String> },
    Models { instance_ref: String },
    Projects { instance_ref: Option<String> },
});
actions!(Sessions {
    // Read metadata from the owner's fixed Codex profile. Thread IDs are descriptive.
    Inventory {
        node_ref: String, instance_ref: String, cwd: Option<String>, cursor: Option<String>,
        limit: Option<u32>, updated_since_ms: Option<i64>, archived: Option<bool>,
    },
    List {
        project_ref: Option<String>, node_ref: Option<String>, instance_ref: Option<String>, cursor: Option<String>, scope: Option<String>, archived: Option<bool>, parent: Option<String>,
        /// Keep only the newest N rows (by last activity). Omit for all rows.
        limit: Option<u32>,
        /// Keep only rows with this status, e.g. running, idle, completed, failed.
        status: Option<String>,
    },
});
actions!(Accounts {
    List {
        harness: Option<String>,
        instance: Option<String>,
        provider: Option<String>,
        account: Option<String>,
    },
});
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
actions!(Session {
    Status {session_ref:String},
    WatchSnapshot {session_ref:String},
    Resolve { harness: String, native_session_id: String, node_ref: Option<String> },
    Archive { session_ref: String, request_key: String },
    Unarchive { session_ref: String, request_key: String },
    Recent { session_ref: String, cursor: Option<String> },
    Context { session_ref: Option<String> },
    Messages { session_ref: String, cursor: Option<String> },
    Attachment { session_ref: String, message_id: String, attachment_id: String },
    Register { instance_ref: String, native_session_id: String, workspace: Option<SessionWorkspace>, request_key: String, cloud_completion: Option<crate::application::claude_web_parent::CloudCompletion> },
    Workspace { session_ref: String, workspace: Option<SessionWorkspace>, request_key: String },
    QueueGet { #[serde(rename = "hostId")] host_id: String, harness: String, #[serde(rename = "sessionId")] session_id: String },
    QueueResume { #[serde(rename = "hostId")] host_id: String, harness: String, #[serde(rename = "sessionId")] session_id: String, #[serde(rename = "inputId")] input_id: String, #[serde(rename = "expectedRevision")] expected_revision: u64 },
});
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Create {
    Named {
        instance_ref: String,
        name: String,
        cwd: String,
        model: Option<String>,
        #[serde(rename = "reasoningEffort")]
        reasoning_effort: Option<String>,
        #[serde(rename = "serviceTier")]
        service_tier: Option<String>,
    },
    Create {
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
    Receipt { session_ref: String, request_key: String },
    Session { settings: Option<crate::domain::turn_settings::TurnSettings>, session_ref: String, message: String, attachments: Option<Vec<InlineAttachment>>, mode: DeliveryMode, request_key: String, sender: Option<DeliveryPeer> },
    ReplyTo { reply_to: String, message: String, mode: DeliveryMode, request_key: String },
    Envelope { settings: Option<crate::domain::turn_settings::TurnSettings>, target: DeliveryPeer, sender: DeliveryPeer, input_id: String, message: String, attachments: Option<Vec<InlineAttachment>> },
});
actions!(Resume { Resume { session_ref: String, request_key: String } });
actions!(Stop { Stop { session_ref: String, request_key: String } });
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
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Export {
    Export {
        #[serde(alias = "sessionId")]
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
            Session::WatchSnapshot { session_ref } | Session::Status { session_ref },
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

fn native_format() -> ExportFormat {
    ExportFormat::Native
}

fn export_schema(mut schema: serde_json::Value) -> serde_json::Value {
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProcessExecution {
    /// Start once through a configured authenticated executor; the deadline is immutable.
    RemoteStart {
        executor_ref: String,
        argv: Vec<String>,
        cwd: String,
        deadline_unix_ms: u64,
        stop_grace_ms: Option<u64>,
    },
    /// Start once on the configured execution node. A stable request key identifies the same job across retries and core restarts.
    Start {
        argv: Vec<String>,
        cwd: String,
        deadline_unix_ms: Option<u64>,
        stop_grace_ms: Option<u64>,
    },
    /// Observe an existing local process by birth and boot identity. Attachment cannot invent an exit code or ownership of an untracked process tree.
    Attach {
        pid: u32,
        boot_id: Option<String>,
        start_ticks: Option<u64>,
        deadline_unix_ms: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ProcessLeaseExit {
    Release,
    Handback,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProcessLeaseBinding {
    pub resource_ref: ResourceRef,
    pub claim_id: String,
    pub revision: u64,
    pub ttl_seconds: u64,
    pub on_exit: ProcessLeaseExit,
    pub handback_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum TimerTrigger {
    Delay { delay_ms: u64 },
    At { at: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct WorkflowTrigger {
    pub webhook: Option<serde_json::Value>,
    pub cron: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Workflow {
    Save {
        instance_ref: Option<String>,
        name: String,
        source: String,
        triggers: Option<Vec<WorkflowTrigger>>,
    },
    List {
        instance_ref: Option<String>,
    },
    Get {
        instance_ref: Option<String>,
        name: String,
    },
    Run {
        instance_ref: Option<String>,
        name: String,
        args: serde_json::Value,
    },
    Status {
        instance_ref: Option<String>,
        run_id: String,
    },
    Cancel {
        instance_ref: Option<String>,
        run_id: String,
    },
    Trigger {
        instance_ref: Option<String>,
        event: serde_json::Value,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Block {
    Save {
        instance_ref: Option<String>,
        name: String,
        source: String,
        signature: String,
    },
    List {
        instance_ref: Option<String>,
    },
    Get {
        instance_ref: Option<String>,
        name: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum WaitKind {
    Process {
        execution: ProcessExecution,
    },
    Session {
        session_ref: String,
    },
    Timer {
        delay_ms: u64,
    },
    Cron {
        expression: String,
        timezone: String,
    },
    File {
        path: String,
    },
    Url {
        url: String,
    },
    WorkflowRun {
        run_id: String,
    },
    Webhook {
        source: String,
        event: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Wait {
    Register {
        session_ref: String,
        request_key: String,
        kind: WaitKind,
        wake_message: String,
    },
    /// Hold this call until a session's turn or a workflow run ends and return
    /// its outcome. Tasks-capable clients run it in the background and wake
    /// the caller; others should keep timeout_ms short.
    Await {
        target: AwaitKind,
        #[serde(default, deserialize_with = "crate::mcp::lax_int::lax_int")]
        timeout_ms: Option<u64>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AwaitKind {
    Session {
        session_ref: String,
    },
    WorkflowRun {
        run_id: String,
        instance_ref: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AutomationRule {
    /// A one-shot wait; its due time is captured only on the first admission.
    Timer {
        trigger: TimerTrigger,
        wake_message: String,
    },
    /// Observe a local filesystem path; this one-shot wait completes when the
    /// observed metadata revision differs from the revision captured at admission.
    FileObservation {
        path: String,
        wake_message: String,
    },
    /// Poll an HTTP endpoint once per owner tick; a transport error arms a
    /// bounded retry and any response completes the wait with durable evidence.
    UrlObservation {
        url: String,
        wake_message: String,
    },
    /// Complete when the stored workflow run reaches a terminal state.
    WorkflowRunCompletion {
        run_id: String,
        wake_message: String,
    },
    /// Admission stores the next fire time captured from the exact schedule;
    /// a late tick delivers at most the missed wake once.
    CronSchedule {
        expression: String,
        timezone: String,
        wake_message: String,
    },
    /// Armed before dispatch, completed only by an admitted event with the
    /// exact durable webhook token.
    WebhookEvent {
        source: String,
        event: Option<String>,
        token: String,
        wake_message: String,
    },
    /// Capture and wait for the exact current native turn of each canonical session.
    SessionCompletion {
        dependencies: Vec<String>,
        wake_message: String,
    },
    Schedule {
        expression: String,
        timezone: String,
    },
    Autopilot {
        instructions: String,
    },
    ChildCompletion {
        child_ref: String,
        wake_message: String,
    },
    /// Register a durable process wait and lease delegation. After armed admission end the turn; the ordinary-code supervisor renews claims and resumes this exact session on terminal evidence.
    ProcessCompletion {
        execution: ProcessExecution,
        #[serde(default)]
        bindings: Vec<ProcessLeaseBinding>,
        wake_message: String,
    },
}
actions!(Automation {
    List { session_ref: Option<String>, cursor: Option<String> },
    WaitStatus { harness: String, native_session_id: String, node_ref: Option<String> },
    Get { rule_ref: String },
    Create { session_ref: String, rule: AutomationRule, request_key: String },
    Reconcile { rule_ref: String, child_ref: String, event_id: String },
    ReconcileProcess { rule_ref: String },
    CancelExecution { rule_ref: String, request_key: String },
    Update { rule_ref: String, revision: u64, rule: AutomationRule },
    Pause { rule_ref: String, revision: u64 },
    Delete { rule_ref: String, revision: u64 },
});

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum Declaration {
    Set {
        worktree: String,
        scope: String,
        purpose: String,
        expires_at: String,
    },
    Remove {
        declaration_ref: String,
    },
}
actions!(Resource {
    Acquire { resource_ref: ResourceRef, holder: String, ttl: Option<u64> },
    Heartbeat { resource_ref: ResourceRef, holder: String },
    LeaseRelease { resource_ref: ResourceRef, holder: String },
    Status { resource_ref: ResourceRef },
    Cancel { resource_ref: ResourceRef, queue_id: String },
    List { scope: Option<ResourceScope>, kind: Option<ResourceKind>, cursor: Option<String> },
    Get { resource_ref: ResourceRef },
    Register { resource_ref: ResourceRef, scope: ResourceScope, kind: ResourceKind, external_ref: String, authority_ref: String, attachment: Option<Attachment> },
    Update { resource_ref: ResourceRef, revision: u64, scope: ResourceScope, kind: ResourceKind, external_ref: String, attachment: Option<Attachment> },
    Claim { resource_ref: ResourceRef, purpose: String, request_key: String, expires_at: Option<String> },
    Renew { resource_ref: ResourceRef, claim_id: String, expires_at: String },
    Release { resource_ref: ResourceRef, claim_id: String },
    Declare { resource_ref: ResourceRef, declaration: Declaration },
    Bind { execution_ref: String, binding: ProcessLeaseBinding },
});

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SettingTarget {
    Node { node_ref: String },
    Instance { instance_ref: String },
    Session { session_ref: String },
}
actions!(Configure {
    SetSession { session_ref: String, settings: crate::domain::turn_settings::TurnSettings },
    Get { target: SettingTarget, key: String },
    Set { target: SettingTarget, key: String, value: serde_json::Value, revision: u64 },
});
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PermissionDecision {
    Allow,
    Deny,
}
actions!(Permission {
    Get { permission_ref: String },
    Respond { permission_ref: String, decision: PermissionDecision, request_key: String },
});
actions!(HumanRequest {
    Create { session_ref: String, question: String, request_key: String, kind: Option<crate::application::human_request::Kind>, incident_ref: Option<String> },
    Get { session_ref: String, request_id: String, include_answer: Option<bool> },
    Resolve { session_ref: String, request_id: String, resolution_ref: String },
    ResolveInteractive { session_ref: String, request_id: String, resolution_ref: Option<String> },
});

#[cfg(test)]
mod tests {
    use super::*;
    use serde::de::DeserializeOwned;
    use serde_json::{Value, json};

    fn parses<T: DeserializeOwned>(value: Value) -> bool {
        serde_json::from_value::<T>(value).is_ok()
    }

    #[test]
    fn catalog_has_unique_names_and_no_legacy_workspace() {
        let names: std::collections::HashSet<_> = TOOL_NAMES.iter().collect();
        assert_eq!(names.len(), TOOL_NAMES.len());
        assert_eq!(names.len(), discovery().len());
        assert!(names.contains(&"resource"));
        assert!(!names.contains(&"workspace"));
    }

    #[test]
    fn public_catalog_uses_flat_workflow_accounts_and_session_operations() {
        let names: std::collections::HashSet<_> = TOOL_NAMES.iter().copied().collect();
        assert!(names.contains("workflow_block"));
        assert!(names.contains("accounts"));
        assert!(!names.contains("block"));
        assert!(!names.contains("session_queue"));
        assert!(!names.contains("launch_codex_cloud"));
        assert!(!names.contains("list_codex_cloud_accounts"));

        let session = discovery().into_iter().find(|tool| tool.name == "session").unwrap();
        let session_actions: std::collections::HashSet<_> = session.input_schema["oneOf"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|branch| branch["properties"]["action"]["const"].as_str())
            .collect();
        assert!(session_actions.contains("queue_get"));
        assert!(session_actions.contains("queue_resume"));

        assert!(dispatch("accounts", json!({"action":"list"})).is_ok());
        assert!(dispatch("create", json!({
            "action":"cloud", "prompt":"p", "name":"n",
            "sender":{"hostId":"h","harness":"claude","nativeSessionId":"s"}
        })).is_ok(), "{:?}", dispatch("create", json!({
            "action":"cloud", "prompt":"p", "name":"n",
            "sender":{"hostId":"h","harness":"claude","nativeSessionId":"s"}
        })));
        assert!(dispatch("session", json!({
            "action":"queue_get", "hostId":"h", "harness":"zcode", "sessionId":"s"
        })).is_ok(), "{:?}", dispatch("session", json!({
            "action":"queue_get", "hostId":"h", "harness":"zcode", "sessionId":"s"
        })));
        assert!(dispatch("session", json!({
            "action":"queue_resume", "hostId":"h", "harness":"zcode", "sessionId":"s",
            "inputId":"k", "expectedRevision":2
        })).is_ok());
    }
    #[test]
    fn discovery_and_dispatch_agree_on_all_action_branches() {
        // Each declared action gets an input that must deserialize and carry the
        // intended access class; the schema must expose exactly those actions.
        let cases = [
            ("job_list", json!({"limit":5}), Access::Read),
            ("job_get", json!({"jobId":"test"}), Access::Read),
            ("job_cancel", json!({"jobId":"test"}), Access::Mutate),
            (
                "session",
                json!({"action":"queue_get","hostId":"n","harness":"zcode","sessionId":"s"}),
                Access::Read,
            ),
            (
                "session",
                json!({"action":"queue_resume","hostId":"n","harness":"zcode","sessionId":"s","inputId":"k","expectedRevision":2}),
                Access::Mutate,
            ),
            (
                "session",
                json!({"action":"resolve","harness":"codex","native_session_id":"native","node_ref":"node"}),
                Access::Read,
            ),
            (
                "deliver",
                json!({"action":"receipt","session_ref":"session","request_key":"original"}),
                Access::Read,
            ),
            (
                "automation",
                json!({"action":"wait_status","harness":"codex","native_session_id":"native","node_ref":"node"}),
                Access::Read,
            ),
            ("discover", json!({"action":"nodes"}), Access::Read),
            ("discover", json!({"action":"instances"}), Access::Read),
            (
                "discover",
                json!({"action":"projects","instance_ref":"i"}),
                Access::Read,
            ),
            (
                "discover",
                json!({"action":"models","instance_ref":"i"}),
                Access::Read,
            ),
            (
                "configure",
                json!({"action":"set_session","session_ref":"s","settings":{"reasoningEffort":"low"}}),
                Access::Mutate,
            ),
            (
                "watch",
                json!({"action":"pin","sessionId":"s","goal":"finish"}),
                Access::Mutate,
            ),
            (
                "watch",
                json!({"action":"unpin","target":{"hostId":"h","harness":"codex","nativeSessionId":"s"}}),
                Access::Mutate,
            ),
            (
                "session",
                json!({"action":"watch_snapshot","session_ref":"s"}),
                Access::Read,
            ),
            ("discover", json!({"action":"model_quotas"}), Access::Read),
            ("accounts", json!({"action":"list"}), Access::Read),
            ("workflow_block", json!({"action":"list"}), Access::Read),
            ("workflow_block", json!({"action":"get","name":"n"}), Access::Read),
            ("workflow_block", json!({"action":"save","name":"n","source":"s","signature":"x"}), Access::Mutate),
            ("workflow", json!({"action":"list"}), Access::Read),
            ("workflow", json!({"action":"get","name":"n"}), Access::Read),
            ("workflow", json!({"action":"status","run_id":"r"}), Access::Read),
            ("workflow", json!({"action":"save","name":"n","source":"s"}), Access::Mutate),
            ("workflow", json!({"action":"run","name":"n","args":{}}), Access::Mutate),
            ("workflow", json!({"action":"cancel","run_id":"r"}), Access::Mutate),
            ("workflow", json!({"action":"trigger","event":{}}), Access::Mutate),
            ("wait", json!({"action":"register","session_ref":"s","request_key":"k","kind":{"kind":"timer","delay_ms":1},"wake_message":"w"}), Access::Mutate),
            ("wait", json!({"action":"await","target":{"kind":"session","session_ref":"s"},"timeout_ms":1000}), Access::Read),
            (
                "session",
                json!({"action":"status","session_ref":"s"}),
                Access::Read,
            ),
            ("watch", json!({"action":"list"}), Access::Read),
            ("watch", json!({"action":"status"}), Access::Read),
            ("watch", json!({"action":"mark_reported"}), Access::Mutate),
            ("sessions", json!({"action":"list"}), Access::Read),
            (
                "sessions",
                json!({"action":"inventory","node_ref":"n","instance_ref":"i"}),
                Access::Read,
            ),
            (
                "session",
                json!({"action":"recent","session_ref":"s"}),
                Access::Read,
            ),
            ("session", json!({"action":"context"}), Access::Read),
            (
                "session",
                json!({"action":"context","session_ref":"s"}),
                Access::Read,
            ),
            (
                "session",
                json!({"action":"archive","session_ref":"s","request_key":"archive"}),
                Access::Mutate,
            ),
            (
                "session",
                json!({"action":"unarchive","session_ref":"s","request_key":"unarchive"}),
                Access::Mutate,
            ),
            (
                "session",
                json!({"action":"register","instance_ref":"browser-profile","native_session_id":"conversation","request_key":"registration"}),
                Access::Mutate,
            ),
            (
                "session",
                json!({"action":"workspace","session_ref":"s","workspace":{"node_ref":"n","path":"/work/project"},"request_key":"workspace"}),
                Access::Mutate,
            ),
            (
                "session",
                json!({"action":"messages","session_ref":"s"}),
                Access::Read,
            ),
            (
                "session",
                json!({"action":"attachment","session_ref":"s","message_id":"m","attachment_id":"file"}),
                Access::Read,
            ),
            (
                "create",
                json!({"action":"named","instance_ref":"i","name":"empty","cwd":"/work"}),
                Access::Mutate,
            ),
            (
                "create",
                json!({"action":"create","instance_ref":"i","prompt":"p","request_key":"k"}),
                Access::Mutate,
            ),
            (
                "create",
                json!({"action":"cloud","prompt":"p","name":"n","sender":{"hostId":"h","harness":"claude","nativeSessionId":"s"}}),
                Access::Mutate,
            ),
            (
                "deliver",
                json!({"action":"session","session_ref":"s","message":"m","mode":"current","request_key":"k"}),
                Access::Mutate,
            ),
            (
                "deliver",
                json!({"action":"reply_to","reply_to":"r","message":"m","mode":"queue","request_key":"k"}),
                Access::Mutate,
            ),
            (
                "resume",
                json!({"action":"resume","session_ref":"s","request_key":"k"}),
                Access::Mutate,
            ),
            (
                "stop",
                json!({"action":"stop","session_ref":"s","request_key":"k"}),
                Access::Mutate,
            ),
            (
                "search",
                json!({"action":"indexed","query":"literal text","mode":"exact"}),
                Access::Read,
            ),
            (
                "search",
                json!({"action":"search","query":"q"}),
                Access::Read,
            ),
            (
                "export",
                json!({"action":"export","session_ref":"s","format":"common"}),
                Access::Read,
            ),
            (
                "automation",
                json!({"action":"list","session_ref":"s"}),
                Access::Read,
            ),
            (
                "automation",
                json!({"action":"get","rule_ref":"r"}),
                Access::Read,
            ),
            (
                "automation",
                json!({"action":"create","session_ref":"s","rule":{"kind":"autopilot","instructions":"i"},"request_key":"k"}),
                Access::Mutate,
            ),
            (
                "automation",
                json!({"action":"update","rule_ref":"r","revision":1,"rule":{"kind":"autopilot","instructions":"i"}}),
                Access::Mutate,
            ),
            (
                "automation",
                json!({"action":"pause","rule_ref":"r","revision":1}),
                Access::Mutate,
            ),
            (
                "automation",
                json!({"action":"delete","rule_ref":"r","revision":1}),
                Access::Mutate,
            ),
            (
                "automation",
                json!({"action":"reconcile","rule_ref":"r","child_ref":"child","event_id":"event"}),
                Access::Mutate,
            ),
            (
                "automation",
                json!({"action":"reconcile_process","rule_ref":"r"}),
                Access::Mutate,
            ),
            (
                "automation",
                json!({"action":"cancel_execution","rule_ref":"r","request_key":"k"}),
                Access::Mutate,
            ),
            ("resource", json!({"action":"list"}), Access::Read),
            (
                "resource",
                json!({"action":"acquire","resource_ref":"r","holder":"owner"}),
                Access::Mutate,
            ),
            (
                "resource",
                json!({"action":"heartbeat","resource_ref":"r","holder":"owner"}),
                Access::Mutate,
            ),
            (
                "resource",
                json!({"action":"lease_release","resource_ref":"r","holder":"owner"}),
                Access::Mutate,
            ),
            (
                "resource",
                json!({"action":"status","resource_ref":"r"}),
                Access::Read,
            ),
            (
                "resource",
                json!({"action":"cancel","resource_ref":"r","queue_id":"q"}),
                Access::Mutate,
            ),
            (
                "resource",
                json!({"action":"get","resource_ref":"r"}),
                Access::Read,
            ),
            (
                "resource",
                json!({"action":"register","resource_ref":"r","scope":{"type":"global"},"kind":{"type":"device"},"external_ref":"e","authority_ref":"a"}),
                Access::Mutate,
            ),
            (
                "resource",
                json!({"action":"update","resource_ref":"r","revision":1,"scope":{"type":"global"},"kind":{"type":"device"},"external_ref":"e"}),
                Access::Mutate,
            ),
            (
                "resource",
                json!({"action":"claim","resource_ref":"r","purpose":"p","request_key":"k"}),
                Access::Mutate,
            ),
            (
                "resource",
                json!({"action":"renew","resource_ref":"r","claim_id":"c","expires_at":"t"}),
                Access::Mutate,
            ),
            (
                "resource",
                json!({"action":"release","resource_ref":"r","claim_id":"c"}),
                Access::Mutate,
            ),
            (
                "resource",
                json!({"action":"declare","resource_ref":"r","declaration":{"operation":"remove","declaration_ref":"d"}}),
                Access::Mutate,
            ),
            (
                "resource",
                json!({"action":"bind","execution_ref":"e","binding":{"resource_ref":"r","claim_id":"c","revision":1,"ttl_seconds":60,"on_exit":"release"}}),
                Access::Mutate,
            ),
            (
                "configure",
                json!({"action":"get","target":{"type":"node","node_ref":"n"},"key":"k"}),
                Access::Read,
            ),
            (
                "configure",
                json!({"action":"set","target":{"type":"node","node_ref":"n"},"key":"k","value":true,"revision":1}),
                Access::Mutate,
            ),
            (
                "permission",
                json!({"action":"get","permission_ref":"p"}),
                Access::Read,
            ),
            (
                "permission",
                json!({"action":"respond","permission_ref":"p","decision":"allow","request_key":"k"}),
                Access::Mutate,
            ),
            (
                "human_request",
                json!({"action":"create","session_ref":"s","question":"q","request_key":"k"}),
                Access::Mutate,
            ),
            (
                "human_request",
                json!({"action":"get","session_ref":"s","request_id":"id"}),
                Access::Read,
            ),
            (
                "human_request",
                json!({"action":"resolve","session_ref":"s","request_id":"id","resolution_ref":"ref"}),
                Access::Mutate,
            ),
            (
                "human_request",
                json!({"action":"resolve_interactive","session_ref":"s","request_id":"id"}),
                Access::Mutate,
            ),
        ];
        let tools: Vec<_> = discovery()
            .into_iter()
            .filter(|tool| !COORDINATION_TOOLS.contains(&tool.name))
            .collect();
        assert_eq!(tools.len(), 23);
        for tool in &tools {
            assert_eq!(tool.input_schema["type"], "object", "{}", tool.name);
        }
        for tool in tools.iter().filter(|t| t.name != "agent_herder_search") {
            if matches!(tool.name, "job_list" | "job_get" | "job_cancel") {
                assert_eq!(tool.input_schema["additionalProperties"], false);
                continue;
            }
            let branches = tool.input_schema["oneOf"].as_array().expect(tool.name);
            let mut advertised = std::collections::BTreeSet::new();
            let mut envelope_branches = 0;
            for branch in branches {
                assert_eq!(
                    branch["additionalProperties"], false,
                    "{}: {branch}",
                    tool.name
                );
                if branch["properties"].get("action").is_none() {
                    if tool.name == "export" {
                        assert_eq!(branch["required"], json!(["sessionId"]));
                        continue;
                    }
                    assert_eq!(
                        tool.name, "deliver",
                        "unexpected non-action branch: {branch}"
                    );
                    let required: std::collections::BTreeSet<_> = branch["required"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|value| value.as_str().unwrap())
                        .collect();
                    assert_eq!(
                        required,
                        ["target", "sender", "inputId", "message"]
                            .into_iter()
                            .collect()
                    );
                    envelope_branches += 1;
                    continue;
                }
                assert!(
                    branch["required"]
                        .as_array()
                        .unwrap()
                        .contains(&json!("action"))
                );
                advertised.insert(
                    branch["properties"]["action"]["const"]
                        .as_str()
                        .unwrap()
                        .to_owned(),
                );
            }
            assert_eq!(envelope_branches, usize::from(tool.name == "deliver"));
            let expected: std::collections::BTreeSet<_> = cases
                .iter()
                .filter(|(name, _, _)| *name == tool.name)
                .map(|(_, value, _)| value["action"].as_str().unwrap().to_owned())
                .collect();
            assert_eq!(advertised, expected, "{}", tool.name);
        }
        for (name, value, access) in cases {
            let schema = &tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap()
                .input_schema;
            let validator = jsonschema::validator_for(schema).unwrap();
            assert!(
                validator.is_valid(&value),
                "schema rejected {name}: {value}"
            );
            let result = dispatch(name, value.clone()).unwrap();
            assert_eq!(result.access, access, "{name}: {value}");
            let mut legacy = value.clone();
            legacy["workspace"] = json!("old");
            assert!(
                !validator.is_valid(&legacy),
                "schema accepted legacy field {name}: {legacy}"
            );
            assert!(
                matches!(dispatch(name, legacy), Err(DispatchError::InvalidInput(_))),
                "dispatch accepted legacy field {name}"
            );
            let mut invalid = value;
            invalid["unexpected"] = json!(true);
            assert!(
                !validator.is_valid(&invalid),
                "schema accepted {name}: {invalid}"
            );
            assert!(
                matches!(dispatch(name, invalid), Err(DispatchError::InvalidInput(_))),
                "{name}"
            );
        }
        assert!(matches!(
            dispatch("missing", json!({})),
            Err(DispatchError::UnknownTool)
        ));
        assert!(matches!(
            dispatch("workspace", json!({"action":"list"})),
            Err(DispatchError::UnknownTool)
        ));
    }
    #[test]
    fn independent_schema_validator_agrees_with_dispatch_on_nested_extra_fields() {
        let cases = [
            (
                "resource",
                json!({"action":"list","scope":{"type":"global"}}),
                "/scope",
            ),
            (
                "resource",
                json!({"action":"list","scope":{"type":"project","project_ref":"p"}}),
                "/scope",
            ),
            (
                "resource",
                json!({"action":"list","scope":{"type":"node","node_ref":"n"}}),
                "/scope",
            ),
            (
                "resource",
                json!({"action":"list","kind":{"type":"device"}}),
                "/kind",
            ),
            (
                "resource",
                json!({"action":"list","kind":{"type":"other","name":"x"}}),
                "/kind",
            ),
            (
                "resource",
                json!({"action":"register","resource_ref":"r","scope":{"type":"global"},"kind":{"type":"device"},"external_ref":"e","authority_ref":"a","attachment":{"node_ref":"n","availability":"available","observed_at":"t"}}),
                "/attachment",
            ),
            (
                "resource",
                json!({"action":"declare","resource_ref":"r","declaration":{"operation":"remove","declaration_ref":"d"}}),
                "/declaration",
            ),
            (
                "resource",
                json!({"action":"declare","resource_ref":"r","declaration":{"operation":"set","worktree":"w","scope":"s","purpose":"p","expires_at":"t"}}),
                "/declaration",
            ),
            (
                "automation",
                json!({"action":"create","session_ref":"s","rule":{"kind":"schedule","expression":"*","timezone":"UTC"},"request_key":"k"}),
                "/rule",
            ),
            (
                "automation",
                json!({"action":"create","session_ref":"s","rule":{"kind":"autopilot","instructions":"i"},"request_key":"k"}),
                "/rule",
            ),
            (
                "configure",
                json!({"action":"get","target":{"type":"node","node_ref":"n"},"key":"k"}),
                "/target",
            ),
            (
                "configure",
                json!({"action":"get","target":{"type":"instance","instance_ref":"i"},"key":"k"}),
                "/target",
            ),
            (
                "configure",
                json!({"action":"get","target":{"type":"session","session_ref":"s"},"key":"k"}),
                "/target",
            ),
        ];
        let tools = discovery();
        for (name, mut value, pointer) in cases {
            let schema = &tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap()
                .input_schema;
            let validator = jsonschema::validator_for(schema).unwrap();
            assert!(
                validator.is_valid(&value),
                "schema rejected {name}: {value}"
            );
            assert!(
                dispatch(name, value.clone()).is_ok(),
                "dispatch rejected {name}: {value}"
            );
            value
                .pointer_mut(pointer)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .insert("unexpected".into(), json!(true));
            assert!(
                !validator.is_valid(&value),
                "schema accepted {name}: {value}"
            );
            assert!(
                matches!(
                    dispatch(name, value.clone()),
                    Err(DispatchError::InvalidInput(_))
                ),
                "dispatch accepted {name}: {value}"
            );
        }
    }
    #[test]
    fn discriminator_required_and_unknown_fields_rejected() {
        assert!(parses::<Discover>(
            json!({"action":"models","instance_ref":"i"})
        ));
        assert!(!parses::<Discover>(json!({"instance_ref":"i"})));
        assert!(!parses::<Discover>(
            json!({"action":"models","instance_ref":"i","extra":true})
        ));
        assert!(!parses::<Session>(json!({"action":"context","self":"s"})));
        assert!(!parses::<Deliver>(
            json!({"action":"session","session_ref":"s","message":"m","mode":"implicit","request_key":"k"})
        ));
    }

    #[test]
    fn workflow_owner_scope_is_accepted_for_routing() {
        assert!(parses::<Workflow>(json!({
            "action":"save",
            "instance_ref":"codex-local",
            "name":"smoke",
            "source":"globalThis.main = async function main() { return true; }"
        })));
        assert!(parses::<Workflow>(json!({
            "action":"run",
            "instance_ref":"codex-local",
            "name":"smoke",
            "args":{}
        })));
        assert!(parses::<Workflow>(json!({
            "action":"status",
            "instance_ref":"codex-local",
            "run_id":"run"
        })));
    }
    #[test]
    fn workflow_catalog_and_jobs_accept_explicit_instance() {
        let list = json!({"action":"list","instance_ref":"codex-local"});
        assert!(parses::<Workflow>(list.clone()));
        assert!(parses::<Block>(list));
        assert!(parses::<JobList>(json!({"instance_ref":"codex-local"})));
        let get = json!({"jobId":"job-1","instance_ref":"codex-local"});
        assert!(parses::<JobGet>(get.clone()));
        assert!(parses::<JobCancel>(get));
    }

    #[test]
    fn resource_actions_have_separate_strict_shapes() {
        assert!(parses::<Resource>(
            json!({"action":"get","resource_ref":"r"})
        ));
        assert!(!parses::<Resource>(
            json!({"action":"get","resource_ref":"r","claim_id":"c"})
        ));
        assert!(!parses::<Resource>(
            json!({"action":"claim","resource_ref":"r","purpose":"work"})
        ));
        assert!(parses::<Resource>(
            json!({"action":"declare","resource_ref":"r","declaration":{"operation":"set","worktree":"/w","scope":"src","purpose":"work","expires_at":"later"}})
        ));
        assert!(!parses::<Resource>(
            json!({"action":"declare","resource_ref":"r","declaration":{"operation":"remove","declaration_ref":"d","purpose":"x"}})
        ));
    }
    #[test]
    fn typed_nested_rules_and_cas_are_enforced() {
        assert!(parses::<Automation>(
            json!({"action":"create","session_ref":"s","rule":{"kind":"schedule","expression":"* * * * *","timezone":"UTC"},"request_key":"k"})
        ));
        assert!(!parses::<Automation>(
            json!({"action":"create","session_ref":"s","rule":{"kind":"schedule","expression":"* * * * *","timezone":"UTC","instructions":"x"},"request_key":"k"})
        ));
        assert!(!parses::<Configure>(
            json!({"action":"set","target":{"type":"node","node_ref":"n"},"key":"k","value":true})
        ));
    }

    #[test]
    fn attachments_are_typed_on_create_session_delivery_and_public_envelope() {
        let peer = json!({"hostId":"node","harness":"chatgpt","nativeSessionId":"native"});
        let tools = discovery();
        for (tool, mut args) in [
            (
                "create",
                json!({"action":"create","instance_ref":"i","prompt":"","request_key":"k"}),
            ),
            (
                "deliver",
                json!({"action":"session","session_ref":"s","message":"","mode":"queue","request_key":"k"}),
            ),
            (
                "deliver",
                json!({"target":peer,"sender":peer,"inputId":"k","message":""}),
            ),
        ] {
            args["attachments"] =
                json!([{"name":"file","mime_type":"text/plain","data_base64":"YQ=="}]);
            let schema = &tools
                .iter()
                .find(|definition| definition.name == tool)
                .unwrap()
                .input_schema;
            let validator = jsonschema::validator_for(schema).unwrap();
            assert!(validator.is_valid(&args));
            assert_eq!(dispatch(tool, args.clone()).unwrap().access, Access::Mutate);
            args["attachments"][0]["path"] = json!("/local/file");
            assert!(!validator.is_valid(&args));
            assert!(dispatch(tool, args).is_err());
        }
    }

    #[test]
    fn exact_delivery_envelope_is_typed_and_uses_input_id_as_request_key() {
        let input = json!({
            "target": {"hostId":"roomhacker-server-100","harness":"opencode","nativeSessionId":"native-target"},
            "sender": {"hostId":"server-44","harness":"codex","nativeSessionId":"native-sender"},
            "inputId":"stable-input-1",
            "message":"bounded work delta"
        });
        let parsed = dispatch("deliver", input.clone()).expect("exact envelope dispatches");
        assert_eq!(parsed.access, Access::Mutate);
        match parsed.request {
            Request::Deliver(Deliver::Envelope {
                target,
                sender,
                input_id,
                message,
                attachments,
                ..
            }) => {
                assert_eq!(target.host_id, "roomhacker-server-100");
                assert_eq!(target.harness, "opencode");
                assert_eq!(target.native_session_id, "native-target");
                assert_eq!(sender.host_id, "server-44");
                assert_eq!(input_id, "stable-input-1");
                assert_eq!(message, "bounded work delta");
                assert!(attachments.is_none());
            }
            other => panic!("unexpected request: {other:?}"),
        }

        let schema = &discovery()
            .into_iter()
            .find(|tool| tool.name == "deliver")
            .unwrap()
            .input_schema;
        assert!(jsonschema::validator_for(schema).unwrap().is_valid(&input));
        assert!(matches!(
            dispatch(
                "deliver",
                json!({"target": input["target"], "sender": input["sender"], "inputId":"stable-input-1"})
            ),
            Err(DispatchError::InvalidInput(_))
        ));
    }
}

#[cfg(test)]
mod await_dispatch_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn await_is_a_read_with_session_and_workflow_targets() {
        let session = dispatch("wait", json!({"action":"await","target":{"kind":"session","session_ref":"session:a"},"timeout_ms":1000})).unwrap();
        assert_eq!(session.access, Access::Read);
        assert!(matches!(session.request, Request::Wait(Wait::Await { target: AwaitKind::Session { .. }, timeout_ms: Some(1000) })));
        let run = dispatch("wait", json!({"action":"await","target":{"kind":"workflow_run","run_id":"r"}})).unwrap();
        assert!(matches!(run.request, Request::Wait(Wait::Await { target: AwaitKind::WorkflowRun { .. }, timeout_ms: None })));
    }
}
