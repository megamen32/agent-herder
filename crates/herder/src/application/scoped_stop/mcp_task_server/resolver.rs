//! Scoped create resolution: which tools route as tasks, and the create resolver.

use super::types::*;
use crate::{
    application::scoped_stop::ScopedAuthority,
    auth::identity::{ConnectionIdentity, Grant},
    mcp::catalog,
    workflows::WorkflowCreateResolver,
};
use std::sync::Arc;

pub(super) fn task_eligible(tool: &str) -> bool {
    matches!(catalog::routed_tool(tool), "create" | "deliver")
}

impl ScopedCreateResolver {
    pub fn new(
        identity: ConnectionIdentity,
        grants: Vec<Grant>,
        authority: Arc<ScopedAuthority>,
        create_policy: Option<
            Arc<dyn super::super::create_prompt::FreshSessionGrantPolicy + Send + Sync>,
        >,
        reconciler: Option<Arc<dyn super::super::task_reconcile::TaskReconciler>>,
    ) -> Self {
        Self {
            identity,
            grants,
            authority,
            create_policy,
            reconciler,
        }
    }
}

impl WorkflowCreateResolver for ScopedCreateResolver {
    fn resolve_create<'a>(
        &'a self,
        task_id: &'a str,
    ) -> crate::mcp::transport::ApplicationFuture<'a> {
        Box::pin(async move {
            if let Some(reconciler) = &self.reconciler {
                let reconciler = reconciler.clone();
                let identity = self.identity.clone();
                let grants = self.grants.clone();
                let task_id = task_id.to_owned();
                let policy = self.create_policy.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    reconciler.reconcile(identity, grants, task_id, policy)
                })
                .await;
            }
            let task = self
                .authority
                .get_create_task_with_policy(
                    &self.identity,
                    &self.grants,
                    task_id,
                    self.create_policy.as_deref(),
                )
                .ok()
                .flatten();
            Some(ScopedTaskServer::ordinary_result(task, task_id))
        })
    }
}
