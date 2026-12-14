use super::*;

#[test]
fn completed_reads_metadata_and_sequenced_errors_remain_failures() {
    let metadata = json!({"workflow":"sample","journal":{"1:http":{"settlement":{"order":1,"result":{"ok":false,"error":"failure","rev":4,"issued_rev":2}}}}});
    let result = json!({"journal":{"2:ask":{"ok":true,"value":1}}});
    for (completed, expected_kind, expected_status) in [(true, "http", "failed"), (false, "ask", "completed")] {
        let output = execution_graph_input(GraphInput { id:"run", metadata:&metadata, result:&result, completed });
        assert_eq!(output["nodes"][0]["kind"], expected_kind);
        assert_eq!(output["nodes"][0]["status"], expected_status);
    }
}

#[test]
fn graph_ignores_calls_inside_literals_comments_and_regex() {
    let source = r#"const a = 'ask()'; // deliver()
const b = /http\(/; mcp('x');"#;
    let graph = definition_graph("sample", 1, source);
    assert_eq!(graph["nodes"].as_array().unwrap().len(), 2);
    assert_eq!(graph["nodes"][1]["operation"], "mcp");
}
