use super::*;

pub struct ProcessAutomationApplication {
    pub(super) authority: Arc<crate::application::scoped_stop::ScopedAuthority>,
    pub(super) instance: InstanceRef,
    pub(super) grants: Vec<Grant>,
    pub(super) policy: Arc<
        dyn crate::application::scoped_stop::create_prompt::FreshSessionGrantPolicy + Send + Sync,
    >,
    pub(super) deliver: Arc<dyn ApplicationPort>,
    pub(super) delivery_mode: catalog::DeliveryMode,
    pub(super) reconciler: Arc<dyn crate::application::scoped_stop::task_reconcile::TaskReconciler>,
    pub(super) config: ProcessRuntimeConfig,
    pub(super) store: ExecutionStore,
    pub(super) automatic_continuation: bool,
}
impl ProcessAutomationApplication {
    pub fn new(
        authority: Arc<crate::application::scoped_stop::ScopedAuthority>,
        instance: InstanceRef,
        grants: Vec<Grant>,
        policy: Arc<
            dyn crate::application::scoped_stop::create_prompt::FreshSessionGrantPolicy
                + Send
                + Sync,
        >,
        deliver: Arc<dyn ApplicationPort>,
        delivery_mode: catalog::DeliveryMode,
        reconciler: Arc<dyn crate::application::scoped_stop::task_reconcile::TaskReconciler>,
        config: ProcessRuntimeConfig,
    ) -> io::Result<Self> {
        config.validate()?;
        let store = ExecutionStore::open(&config.execution_root, &config.node_ref)?;
        if let Some(policy) = &config.scratch_policy {
            store.install_scratch_policy(policy)?;
        }
        Ok(Self {
            authority,
            instance,
            grants,
            policy,
            deliver,
            delivery_mode,
            reconciler,
            config,
            store,
            automatic_continuation: true,
        })
    }
    /// Supplied by the installed owner capability, never by an MCP caller.
    pub fn with_automatic_continuation(mut self, enabled: bool) -> Self {
        self.automatic_continuation = enabled;
        self
    }
}
