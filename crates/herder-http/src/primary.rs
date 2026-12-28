//! The owner that answers for the whole process when no single owner is named. It is looked up
//! for each call: a reconnected adapter gets a new server, and an adapter that comes up may take
//! the place of one that is down.
use herder::{application::scoped_stop::mcp_task_server::ScopedTaskServer, mcp::catalog::Dispatched};
use rmcp::model::CallToolResult;
use std::sync::Arc;

#[derive(Clone)]
pub struct Primary(Arc<dyn Fn() -> Arc<ScopedTaskServer> + Send + Sync>);

impl Primary {
    pub fn live(find: impl Fn() -> Arc<ScopedTaskServer> + Send + Sync + 'static) -> Self {
        Self(Arc::new(find))
    }

    pub fn now(&self) -> Arc<ScopedTaskServer> {
        (self.0)()
    }

    pub async fn panel_call(&self, request: Dispatched) -> Option<CallToolResult> {
        self.now().panel_call(request).await
    }
}

/// One owner that never changes.
impl From<Arc<ScopedTaskServer>> for Primary {
    fn from(server: Arc<ScopedTaskServer>) -> Self {
        Self::live(move || server.clone())
    }
}
