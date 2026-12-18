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

pub use workflows_core::store_model::{WorkflowFile, WorkflowStateEntry, WorkflowStateView};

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

pub(crate) use workflows_core::store_model::check_state_lifetime;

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
