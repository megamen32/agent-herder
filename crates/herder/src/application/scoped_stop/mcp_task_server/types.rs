//! Scoped task server and create-resolver state.

use crate::{
    application::scoped_stop::ScopedAuthority,
    auth::identity::{ConnectionIdentity, Grant},
    mcp::transport::NativeServer,
};
use std::sync::Arc;

#[derive(Clone)]
pub struct ScopedTaskServer {
    pub(super) question_adapter: Option<super::QuestionAdapter>,
    pub(super) forms: Option<crate::adapters::opencode::read::OpenCodeSessionReader>,
    pub(super) inner: NativeServer,
    pub(super) identity: ConnectionIdentity,
    pub(super) grants: Vec<Grant>,
    pub(super) authority: Arc<ScopedAuthority>,
    pub(super) create_policy:
        Option<Arc<dyn super::super::create_prompt::FreshSessionGrantPolicy + Send + Sync>>,
    pub(super) reconciler: Option<Arc<dyn super::super::task_reconcile::TaskReconciler>>,
}

#[derive(Clone)]
pub struct ScopedCreateResolver {
    pub(super) identity: ConnectionIdentity,
    pub(super) grants: Vec<Grant>,
    pub(super) authority: Arc<ScopedAuthority>,
    pub(super) create_policy:
        Option<Arc<dyn super::super::create_prompt::FreshSessionGrantPolicy + Send + Sync>>,
    pub(super) reconciler: Option<Arc<dyn super::super::task_reconcile::TaskReconciler>>,
}
