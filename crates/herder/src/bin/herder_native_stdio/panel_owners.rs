use super::{MultiOwner, ScopedTaskServer};

impl MultiOwner {
    /// Keep panel reads on each binding's own identity and admission path.
    pub fn panel_owners(&self) -> impl Iterator<Item = (&str, &str, &str, ScopedTaskServer)> {
        self.bindings.iter().map(|b| {
            (
                b.instance.instance_id.as_str(),
                b.instance.node.0.as_str(),
                b.harness.as_str(),
                b.server.clone(),
            )
        })
    }
}
