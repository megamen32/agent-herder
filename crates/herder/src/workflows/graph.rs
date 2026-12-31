use super::*;
pub use workflows_core::graph::{GraphInput, definition_graph, execution_graph_input};

pub fn execution_graph(run: &JobRecord) -> Value {
    let mut graph = execution_graph_input(GraphInput { id: &run.id, metadata: run.metadata.as_ref().unwrap_or(&Value::Null), result: run.result.as_ref().unwrap_or(&Value::Null), completed: run.state == JobState::Completed });
    graph["status"] = json!(run.state);
    for group in ["nodes", "child_sessions"] {
        for row in graph[group].as_array_mut().into_iter().flatten() {
            if let Some(link) = dispatch_link(row) {
                row["session"] = json!(link);
            }
        }
    }
    graph
}

fn dispatch_link(row: &Value) -> Option<crate::session_link::SessionLink> {
    use crate::session_link::{SessionRoute, session_link};
    let harness = row["harness"].as_str()?;
    let id = row["native_session_id"].as_str()?;
    let route = match row["session_ref"].as_str() {
        Some(reference) if reference.starts_with("session:") => SessionRoute::Reference(reference),
        _ if row["remote"] == false => SessionRoute::Native { id, host: None },
        _ => return None,
    };
    session_link("", harness, id, route)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_remote_workflow_link_keeps_its_exact_reference() {
        let row = json!({"harness":"claude","native_session_id":"cse_x","session_ref":"session:abc","remote":true});
        let link = dispatch_link(&row).unwrap();
        assert_eq!(link.label, "claude/cse_x");
        assert_eq!(link.url, "/#/session/session%3Aabc");
        assert!(dispatch_link(&json!({"native_session_id":"bare"})).is_none());
    }
}
