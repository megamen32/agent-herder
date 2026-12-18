use super::*;

pub type ResourceFuture<'a, T> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<T, String>> + Send + 'a>>;

pub struct ResourceSubscription<'a> {
    pub id: String,
    pub accepted_uris: Vec<String>,
    pub notifications: tokio::sync::mpsc::UnboundedReceiver<()>,
    pub read: Box<dyn Fn() -> ResourceFuture<'a, Option<Value>> + Send + 'a>,
}

pub trait WorkflowResourceTransport: Send + Sync {
    fn subscribe<'a>(
        &'a self,
        target: &'a str,
        uri: &'a str,
    ) -> ResourceFuture<'a, ResourceSubscription<'a>>;
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowStateView {
    pub workflow: String,
    pub key: String,
    pub value: Option<Value>,
    pub metadata: Option<Value>,
    pub secret: bool,
    pub redacted: bool,
    pub secret_ref: Option<String>,
    pub revision: u64,
    pub last_writer_run: Option<String>,
    pub last_writer_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct WorkflowStateEntry {
    pub(crate) workflow: String,
    pub(crate) key: String,
    pub(crate) value: Value,
    pub(crate) metadata: Option<Value>,
    pub(crate) secret: bool,
    pub(crate) secret_ref: Option<String>,
    pub(crate) revision: u64,
    pub(crate) last_writer_run: Option<String>,
    pub(crate) last_writer_at_ms: u64,
    pub(crate) last_writer_key: String,
}

impl WorkflowStateEntry {
    pub(crate) fn view(&self) -> WorkflowStateView {
        WorkflowStateView {
            workflow: self.workflow.clone(),
            key: self.key.clone(),
            value: (!self.secret).then(|| self.value.clone()),
            metadata: self.metadata.clone(),
            secret: self.secret,
            redacted: self.secret,
            secret_ref: self.secret_ref.clone(),
            revision: self.revision,
            last_writer_run: self.last_writer_run.clone(),
            last_writer_at_ms: self.last_writer_at_ms,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkflowFile {
    pub(crate) workflows: Vec<WorkflowDefinition>,
    #[serde(default)]
    pub(crate) explicit_triggers: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub(crate) revisions: Vec<WorkflowRevision>,
    #[serde(default)]
    pub(crate) automations: Vec<WorkflowAutomation>,
    #[serde(default)]
    pub(crate) state: Vec<WorkflowStateEntry>,
    #[serde(default)]
    pub(crate) state_revisions: BTreeMap<String, u64>,
    #[serde(default)]
    pub(crate) state_deletions: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub(crate) state_receipts: BTreeMap<String, WorkflowStateView>,
    #[serde(default)]
    pub(crate) state_receipt_fingerprints: BTreeMap<String, String>,
    #[serde(default)]
    pub(crate) deleted_workflow_revisions: BTreeMap<String, u64>,
    #[serde(default)]
    pub(crate) automation_revisions: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct WorkflowEnvelope<T> {
    // Older Rust writers require a vector here, even if they default missing fields.
    pub(crate) workflows: (),
    pub(crate) herder_workflows_v2: T,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum StoredWorkflows {
    Current(WorkflowEnvelope<WorkflowFile>),
    Legacy(WorkflowFile),
    LegacyTypeScript(Vec<LegacyTypeScriptWorkflow>),
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LegacyTypeScriptWorkflow {
    pub(crate) name: String,
    pub(crate) source: String,
    pub(crate) updated_at: String,
}

pub(crate) fn check_state_lifetime(file: &WorkflowFile, workflow: &str, revision: Option<u64>) -> io::Result<()> {
    if let Some(revision) = revision
        && file.deleted_workflow_revisions.get(workflow).is_some_and(|deleted| revision <= *deleted)
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "workflow lifetime changed"));
    }
    Ok(())
}

/// Durable workflow source storage. The file is replaced atomically so a
/// restart observes either the previous definition or the complete new one.
#[derive(Debug, Clone)]
pub struct WorkflowRepository {
    pub(crate) path: PathBuf,
    pub(crate) lock: Arc<Mutex<()>>,
}

pub(crate) fn lock_error<T>(_: std::sync::PoisonError<T>) -> io::Error {
    io::Error::other("workflow store unavailable")
}

pub(crate) fn invalid_data(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}
