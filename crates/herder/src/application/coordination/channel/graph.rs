//! Borrow the channel's replay indexes for the shared graph algorithms.

use super::{Channel, Task};
use work_graph::{Lookup, Node, Tree};

impl Node for Task {
    fn id(&self) -> &str {
        &self.id
    }

    fn parent(&self) -> Option<&str> {
        self.parent.as_deref()
    }

    fn after(&self) -> &[String] {
        &self.after
    }

    fn is_open(&self) -> bool {
        self.goal.state.open()
    }
}

impl Lookup for Channel {
    type Node = Task;

    fn get(&self, key: &str) -> Option<&Task> {
        self.tasks.get(key)
    }
}

impl Tree for Channel {
    fn child_candidates(&self, parent_key: &str) -> impl Iterator<Item = &Task> {
        self.children
            .get(parent_key)
            .into_iter()
            .flatten()
            .filter_map(|id| self.tasks.get(id))
    }
}
