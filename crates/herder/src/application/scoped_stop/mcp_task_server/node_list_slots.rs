use super::*;

impl ScopedTaskServer {
    pub fn set_node_list_slots(&mut self, slots: Arc<tokio::sync::Semaphore>) {
        self.inner.set_node_list_slots(slots);
    }
}
