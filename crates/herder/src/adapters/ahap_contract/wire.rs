use super::{PermissionResponse, ServiceTier};
use crate::domain::{extension_change::ExtensionChange, extensions::{ExtensionKind, ExtensionScope}};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, num::NonZeroU32};

pub type Object = BTreeMap<String, Value>;
pub type Profile = BTreeMap<String, String>;

// Fields before `;` are required; fields after it are omitted when absent.
macro_rules! dto {
    ($name:ident { $($(#[$a:meta])* $key:ident: $ty:ty),* ; $($(#[$b:meta])* $opt:ident: $other:ty),* $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all = "camelCase")]
        pub struct $name {
            $($(#[$a])* pub $key: $ty,)*
            // Default allows omission; required strips the implicit null branch.
            $($(#[$b])* #[serde(default,skip_serializing_if="Option::is_none")] #[schemars(required)] pub $opt: Option<$other>,)*
        }
    }
}
macro_rules! choices {
    ($name:ident, $case:literal, $($key:ident),+) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
        #[serde(rename_all=$case)]
        pub enum $name { $($key),+ }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum Version {
    #[serde(rename = "0.1")]
    V01,
}
choices!(DeliveryMode, "lowercase", Queue, Sync, Steer, Start);
dto!(InitializeParams { ahap_version:Version, harness:String;
    protocol_version:String, build_version:String, capabilities:Object });
dto!(InitializeResult { harness:String, capabilities:Capabilities;
    name:String, protocol_version:String, build_version:String });
fn method_names<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let names = Vec::<String>::deserialize(d)?;
    let mut seen = std::collections::HashSet::new();
    if names.iter().any(|s| s.is_empty() || !seen.insert(s)) {
        return Err(serde::de::Error::custom(
            "expected unique nonempty method names",
        ));
    }
    Ok(names)
}
dto!(Capabilities { #[serde(deserialize_with="method_names")]
    #[schemars(extend("uniqueItems"=true,"items"={"type":"string","minLength":1}))]
    methods:Vec<String>, #[serde(flatten)] extra:Object;
    delivery_modes:Vec<DeliveryMode>, control_capabilities:ControlCapabilities,
    create_inside_session:bool, native_protocol:String, native_start_admission:String, native_automatic_continuation:String,
    browser_features:BrowserFeatures, stop_hook:StopHook, single_turn:bool,
    quota_wait:bool, quota_fallback:bool, quota_operator:bool, quota_retry429:bool,
    quota_continuation_prefix:String });
dto!(StopHook { ingress_id:String; });
dto!(ControlCapabilities { #[serde(flatten)] extra:Object; stable_input_id_required:bool,
    image_input:bool,file_input:bool,session_attachment_delivery_v1:bool,steer:bool,cancel_turn:bool,detach:bool,resume:bool,
    terminate:bool,recover:bool,fork:bool,model_switch:bool,subagents:bool,events:bool,projects:bool });
dto!(BrowserFeatures { #[serde(flatten)] extra:Object; native_conversation_ids:bool,
    queue_after_generation:bool,chat_creation:bool,account_archive_via_cdp:bool,projects:bool });
dto!(RpcError { code:i32,message:String; data:Value });
pub mod error_code {
    pub const PARSE: i32 = -32700;
    pub const INVALID_REQUEST: i32 = -32600;
    pub const METHOD_NOT_FOUND: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    pub const INTERNAL: i32 = -32603;
    pub const ADAPTER: i32 = -32000;
    pub const FRAME_TOO_LARGE: i32 = -32001;
}

dto!(Empty {;});
dto!(Id {id:String;});
dto!(ObserveTurn {id:String;turn_id:String,last_message_id:String});
dto!(ObserveTurnResult {session_id:String,observation:crate::workflows::AskObservation;turn_id:String});
dto!(Model {model:String;});
dto!(FindNamed {name:String,cwd:String;});
dto!(ListSessions {;options:ListSessionsOptions});
dto!(ListSessionsOptions {;limit:NonZeroU32,cwd:String});
dto!(GetSession {id:String;options:GetSessionOptions});
dto!(GetSessionOptions {;include_metrics:bool,include_limit:bool,attachment_delivery_only:bool});
dto!(CoordinationAdmission {id:String,input_id:String;});
dto!(Admission {id:String,input_id:String;cwd:String});
dto!(History {id:String,limit:NonZeroU32;cursor:String});
dto!(Messages {id:String;limit:NonZeroU32,recover_input_id:String});
dto!(ReadHistory {options:HistoryOptions;});
dto!(HistoryOptions {ids:Vec<String>,from_ms:i64,to_ms:i64;after:BTreeMap<String,u64>});
dto!(HistorySpan {entries:Vec<HistoryEntry>,read:Vec<String>,pending:Vec<String>;next:BTreeMap<String,u64>});
dto!(HistoryEntry {id:String,at_ms:i64,role:String,text:String;});
dto!(MessagePage {id:String;limit:NonZeroU32});
dto!(Catalog {;force_refresh:bool});
dto!(Stop {id:String;input_id:String});
dto!(Cancel {id:String;input_id:String,input_message_id:String});
dto!(Recover {id:String;message:String});
dto!(RespondPermission {#[serde(alias="sessionId")] id:String,permission_id:String,response:PermissionResponse;remember:bool,expected_detail:PermissionReplyDetail});
dto!(SetTier {id:String,tier:ServiceTier;});
dto!(ChangeModel {id:String,model:String;});
dto!(Pin {id:String,pinned:bool;});
dto!(Rename {id:String,options:RenameOptions;});
dto!(RenameOptions {title:String;expected_prior_title:String});
dto!(Compact {id:String,options:CompactSessionOptions;});
dto!(CompactSessionOptions {input_id:String;expected_user_message_id:String});
dto!(SetPermissions {id:String,options:SetPermissionsOptions;});
dto!(SetPermissionsOptions {;allowed_tools:String,mode:String});
choices!(
    TaskClass,
    "lowercase",
    Investigation,
    Edit,
    Refactor,
    Architecture,
    Debug,
    Review,
    Monitor,
    Judge,
    Triage
);
choices!(
    Effort,
    "lowercase",
    None,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
    Ultra
);
choices!(ClaudeEffort, "lowercase", Low, Medium, High, Xhigh, Max);
choices!(
    PermissionMode,
    "camelCase",
    Default,
    Plan,
    AcceptEdits,
    DontAsk
);
dto!(Create {options:CreateSessionOptions;});
dto!(CreateSessionOptions {name:String,cwd:String;model:String,service_tier:ServiceTier,
    parent:String,request_key:String,prompt:String,
    task_class:TaskClass,reasoning_effort:Effort,latency_sensitive:bool,effort:ClaudeEffort,
    thinking_budget:u32,permission_mode:PermissionMode,health_recovery:bool,full_access:bool,mode:String});
choices!(Origin, "lowercase", Human, Automation);
choices!(Automation, "lowercase", Automation);
choices!(Purpose, "lowercase", Autopilot);
choices!(AttachmentKind, "lowercase", Image, File);
dto!(MessageImage {id:String,path:String,file_name:String,mime_type:String,bytes:u64;kind:AttachmentKind});
dto!(RecoveryBoundary {turn_id:String,user_message_id:String,completed_at:u64;});
dto!(Binding {name:String,cwd:String,generation:String;});
dto!(Send {id:String,options:SendMessageOptions;});
dto!(SendMessageOptions {message:String;input_id:String,queue:bool,steer:bool,start:bool,
    active_turn_only:bool,expected_turn_id:String,model:String,task_class:TaskClass,
    reasoning_effort:Effort,latency_sensitive:bool,service_tier:ServiceTier,origin:Origin,
    images:Vec<MessageImage>,automation_purpose:Purpose,retained_inbox_ids:Vec<String>,
    recovery_boundary:RecoveryBoundary,expected_task_binding:Binding,human_requested_at:u64});
dto!(Active {id:String,options:ActiveOptions;});
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ActiveOptions {
    #[schemars(length(min = 1))]
    pub message: String,
    #[schemars(length(min = 1))]
    pub input_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(required)]
    pub origin: Option<Automation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(required)]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(required)]
    pub task_class: Option<TaskClass>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(required)]
    pub reasoning_effort: Option<Effort>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(required)]
    pub latency_sensitive: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(required)]
    pub service_tier: Option<ServiceTier>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with="Option<bool>",extend("const"=false))]
    pub queue: Option<FixedBool<false>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with="Option<bool>",extend("const"=true))]
    pub steer: Option<FixedBool<true>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[schemars(with="Option<bool>",extend("const"=true))]
    pub active_turn_only: Option<FixedBool<true>>,
}
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "bool", into = "bool")]
pub struct FixedBool<const B: bool>;
impl<const B: bool> TryFrom<bool> for FixedBool<B> {
    type Error = &'static str;
    fn try_from(input: bool) -> Result<Self, Self::Error> {
        (input == B)
            .then_some(Self)
            .ok_or("invalid active-turn flag")
    }
}
impl<const B: bool> From<FixedBool<B>> for bool {
    fn from(_: FixedBool<B>) -> bool {
        B
    }
}

choices!(
    AgentStatus,
    "snake_case",
    Running,
    Idle,
    NeedsInput,
    Stopped,
    Error
);
choices!(TurnState, "lowercase", Running, Finished);
choices!(
    Outcome,
    "snake_case",
    Completed,
    Failed,
    Stopped,
    NeedsInput
);
// A required nullable field is different from an omitted key on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum Nullable<T> {
    Value(T),
    Null(()),
}
dto!(CodexTurnState {session_id:String,turn_id:String,state:TurnState,outcome:Nullable<Outcome>,
    finished_at:Nullable<String>,last_assistant_message:Nullable<String>;parent_thread_id:String});
dto!(PermissionRequest {id:String,#[serde(rename="type")] kind:String,description:String;tool_name:String,details:String});
dto!(AgentSession {id:String,harness:String,status:AgentStatus,title:String,cwd:String,host_id:String,
    last_activity:String,needs_permission:bool;launch_cwd:String,model:String,permission_details:PermissionRequest,
    parent_thread_id:String,native_input_message_id:String,
    message_count:u64,cost_usd:f64,duration_sec:f64,last_message:String,short_id:String,meta:Object});
// The second result is only valid for the explicit attachmentDeliveryOnly option.
dto!(AttachmentDelivery {image_input:bool,file_input:bool,max_files:NonZeroU32,max_total_bytes:NonZeroU32;});
dto!(SessionAttachmentMeta {attachment_delivery:AttachmentDelivery;});
dto!(SessionAttachmentMetadata {id:String,meta:SessionAttachmentMeta;});
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum GetSessionResult {
    Full(AgentSession),
    AttachmentMetadata(SessionAttachmentMetadata),
}
dto!(SessionSnapshotReceipt {exhaustive:bool,observed_at:String,source:String;reason:String});
dto!(NativeWorkspaceDirectory {host_id:String,harness:String,session_id:String,cwd:String;});
dto!(Target {host_id:String,harness:String,session_id:String;});
choices!(Scope, "lowercase", Session, Workspace, Runtime);
dto!(PendingRequest {id:String;turn_id:String,item_id:String,tool_name:String,command:String,
    reason:String,can_respond:bool,unsupported_reason:String,native_method:String,resources:Vec<String>});
/// The exact bounded plain-text facts shown before an owner approves one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
pub struct PermissionReplyDetail {
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub reason: Option<String>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub command: Option<String>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub resources: Option<Vec<String>>,
}
impl PermissionReplyDetail {
    pub fn from_pending(request: &PendingRequest) -> Option<Self> {
        let detail=Self {tool_name:request.tool_name.clone(),reason:request.reason.clone(),command:request.command.clone(),resources:request.resources.clone()};
        detail.valid().then_some(detail)
    }
    pub fn valid(&self) -> bool {
        let text_valid=|text:&str,max:usize|text.len()<=max && !text.chars().any(|c| (c.is_control()&&!matches!(c,'\n'|'\t')) || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'));
        let fields=[(&self.tool_name,256),(&self.reason,4096),(&self.command,8192)];
        let resources_valid=self.resources.as_ref().is_none_or(|rows|rows.len()<=64 && rows.iter().all(|s|text_valid(s,8192))
            && rows.iter().map(|s|s.len()).sum::<usize>()<=8192);
        resources_valid && fields.iter().all(|(field,max)|field.as_ref().is_none_or(|text|text_valid(text,*max)))
            && (fields.iter().any(|(field,_)|field.as_ref().is_some_and(|text|!text.trim().is_empty()))
                || self.resources.as_ref().is_some_and(|rows|rows.iter().any(|text|!text.trim().is_empty())))
    }
}
dto!(HarnessPermissionState {target:Target,scope:Scope,can_set_mode:bool,pending_requests:Vec<PendingRequest>,
    observed_at:String;current_mode:String,supported_modes:Vec<String>});
dto!(NativeSessionSettings {model:Nullable<String>,reasoning_effort:Nullable<String>,
    service_tier:Nullable<ServiceTier>,sandbox:Value,approval_policy:Value;});
choices!(SessionScope, "lowercase", Session);
choices!(AppliesTo, "kebab-case", SubsequentTurns);
dto!(SessionServiceTierState {session_id:String,scope:SessionScope,can_set:bool,applies_to:AppliesTo;
    service_tier:ServiceTier,native_service_tier:Nullable<String>,observed_at:String,reason:String});
choices!(
    AdmissionState,
    "snake_case",
    NotFound,
    Admitted,
    Failed,
    Unknown
);
dto!(MessageAdmissionResult {state:AdmissionState;pending:bool,error:String,receipt:ControlResult});
choices!(
    Submission,
    "snake_case",
    NotSubmitted,
    Accepted,
    Pending,
    Unknown
);
choices!(AdmissionKind, "snake_case", CurrentTurnContext);
choices!(
    Interrupt,
    "snake_case",
    Acknowledged,
    NotSent,
    NotAttemptedNoKnownHandoff,
    RequiredOrReconcile
);
choices!(QuotaClass, "snake_case", QuotaExhausted);
dto!(QuotaFailure {classification:QuotaClass;reset_at:String});
dto!(QuotaBlock {reason:String,remaining_percent:Nullable<f64>,resets_at:Nullable<u64>;});
dto!(SettingsDecision {model:Nullable<String>,task_class:TaskClass,reasoning_effort:Effort,
    service_tier:ServiceTier,effort_reason:String,tier_reason:String;});
dto!(ControlResult {ok:bool,#[serde(flatten)] extra:Object;error:String,settings_decision:SettingsDecision,
    effective_settings:NativeSessionSettings,admission:Submission,quota_failure:QuotaFailure,
    admission_kind:AdmissionKind,not_submitted:bool,turn_id:String,input_id:String,native_input_message_id:String,
    admitted:bool,admission_unknown:bool,non_retryable:bool,quota_block:QuotaBlock,pending:bool,
    session_id:String,held:bool,native_interrupt:Interrupt});
pub type SendMessageResult = ControlResult;
pub type ResumeResult = ControlResult;
dto!(SessionRenameOutcome {#[serde(flatten)] control:ControlResult;previous_title:Nullable<String>,title:String});
dto!(SessionServiceTierResult {#[serde(flatten)] control:ControlResult,applies_to:AppliesTo;
    service_tier:ServiceTier,native_service_tier:Nullable<String>});
dto!(ClaudeCancellation {session_id:String,input_message_id:String,cancelled:bool;});
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum CancelResult {
    Control(ControlResult),
    Claude(ClaudeCancellation),
}

choices!(Role, "lowercase", User, Assistant, Tool, System);
choices!(
    PartKind,
    "snake_case",
    Text,
    Thinking,
    ToolCall,
    ToolResult,
    Image
);
choices!(InputType, "lowercase", Synthetic);
dto!(SessionMessagePart {#[serde(rename="type")] kind:PartKind;image_url:String,file_name:String,
    text:String,name:String,input:Value,output:String,error:bool});
dto!(SessionMessageView {id:String,role:Role,parts:Vec<SessionMessagePart>;model:String,
    native_message_id:String,native_input_type:InputType,source_command_id:String,session_id:String,
    turn_id:String,phase:String,completion_status:String,end_turn:bool,native_parent_message_id:String,
    input_id:String,timestamp:String,text:String});
dto!(ArchiveIndexObservation {id:String,metadata:Object;});
dto!(ArchiveObservation {messages:Vec<SessionMessageView>,
    #[serde(rename="index_observations")] index_observations:Vec<ArchiveIndexObservation>;});
choices!(HistorySource, "kebab-case", NativeDb);
dto!(SessionMessageHistoryPage {session_id:String,source:HistorySource,messages:Vec<SessionMessageView>,complete:bool;});
dto!(NativeMessageLinkage {;latest_user_id:String,final_assistant_id:String,final_assistant_native_parent_message_id:String});
choices!(
    SourceKind,
    "kebab-case",
    NativeFile,
    NativeApi,
    ObservedAcpEvents,
    ObservedCliOutput,
    ObservedGatewayMessages
);
choices!(Format, "lowercase", Jsonl, Json, Text, Unknown);
choices!(Coverage, "lowercase", Native, Partial, None);
dto!(TranscriptSource {kind:SourceKind,location:String,format:Format;});
dto!(RawTranscriptExport {#[serde(rename="bytes_base64")] bytes_base64:String,complete:bool,
    source:TranscriptSource,timestamp_coverage:Coverage;limitations:Vec<String>});
dto!(NativeItem {id:String,#[serde(rename="type")] kind:String,#[serde(flatten)] extra:Object;});
dto!(CodexHistoryItem {turn_id:String,item:NativeItem;started_at_ms:Nullable<u64>,completed_at_ms:Nullable<u64>});
choices!(
    AuthorKind,
    "lowercase",
    Human,
    Assistant,
    Tool,
    System,
    Unknown
);
choices!(TranscriptKind, "snake_case", Message, ToolCall, ToolResult);
dto!(Author {kind:AuthorKind;id:String,source_role:String});
dto!(TranscriptEvent {event_id:String,kind:TranscriptKind,author:Author;native_event_id:String,
    turn_id:String,timestamp:String,text:String,tool_name:String,tool_call_id:String,payload:Value});
dto!(ItemPage {data:Vec<CodexHistoryItem>;next_cursor:Nullable<String>});
dto!(EventPage {events:Vec<TranscriptEvent>,next_cursor:Nullable<String>;});
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(untagged)]
pub enum CodexHistoryPage {
    Items(ItemPage),
    Events(EventPage),
}
choices!(ModelSource, "lowercase", Live, Config);
dto!(ModelEntry {id:String;display_name:String,is_default:bool,hidden:bool});
dto!(ModelObservation {source:ModelSource,models:Vec<ModelEntry>;});
dto!(Project {id:String,name:String;chat_count:u64,archived:bool});
dto!(ListExtensions {;options:ListExtensionsOptions});
dto!(ListExtensionsOptions {;kind:ExtensionKind,cwd:String});
// Never headers, environment, command arguments or a full URL: `target` is a program name or an origin.
dto!(Extension {kind:ExtensionKind,name:String,scope:ExtensionScope,status:String;
    error:String,transport:String,target:String,source:String,description:String,project:String});
dto!(ApplyExtension {options:ExtensionChange;});
choices!(ExtensionOutcome, "snake_case", Working, NeedsLogin, NotConnected, Disabled, Removed, NotConfirmed);
// What the harness itself shows after the change; `changed:false` means it was already so.
dto!(ExtensionReceipt {outcome:ExtensionOutcome,changed:bool,scope:ExtensionScope;status:String,error:String,source:String,login:ExtensionLogin});
dto!(ApplySkillSwitch {options:SkillSwitchOptions;});
dto!(SkillSwitchOptions {changes:Vec<ExtensionChange>;});
dto!(SkillSwitchResult {name:String;receipt:ExtensionReceipt,code:String});
// The tab that waits for a person's or an agent's login: the page without its query, never a password.
dto!(ExtensionLogin {url:String,browser_id:String,tab_id:u64;});
