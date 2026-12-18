use super::*;
pub use workflows_core::graph::{GraphInput, definition_graph, execution_graph_input, literal_argument};

pub fn execution_graph(run: &JobRecord) -> Value {
    execution_graph_input(GraphInput { id: &run.id, metadata: run.metadata.as_ref().unwrap_or(&Value::Null), result: run.result.as_ref().unwrap_or(&Value::Null), completed: run.state == JobState::Completed })
}
