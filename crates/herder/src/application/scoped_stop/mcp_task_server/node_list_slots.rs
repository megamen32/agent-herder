use super::*;

impl ScopedTaskServer {
    pub fn set_node_list_slots(&mut self, slots: Arc<tokio::sync::Semaphore>) {
        self.inner.set_node_list_slots(slots);
    }
}
pub fn configured_node_list_slots(profile: Option<&serde_json::Value>) -> usize {
    let configured = profile.map(ToString::to_string);
    let default = crate::mcp::limits::resolve_limit(
        configured.as_deref(),
        crate::mcp::limits::DEFAULT_NODE_LIST_SLOTS,
        1,
        crate::mcp::limits::MAX_CONFIGURED_LIMIT,
    );
    crate::mcp::limits::resolve_limit(
        std::env::var("HERDER_SESSION_LIST_NODE_SLOTS")
            .ok()
            .as_deref(),
        default,
        1,
        crate::mcp::limits::MAX_CONFIGURED_LIMIT,
    )
}
