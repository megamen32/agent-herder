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

#[test]
fn literal_argument_labels_only_plain_string_literals() {
    for (source, expected) in [
        (r#"phase("Review PR")"#, Some("Review PR")),
        ("phase( 'it\\'s' )", Some("it's")),
        ("agent(`multi\n  line`)", Some("multi line")),
        ("agent(`hi ${name} in ${repo({a})}!`)", Some("hi … in …!")),
        ("agent(prompt)", None),
        ("agent(\"\")", None),
        ("agent(\"open", None),
        ("log(\"a\nb\")", None),
        (r#"phase("Review\nPR")"#, Some("Review PR")),
        (r#"phase("caf\u00e9 \u{1F600} \x41")"#, Some("café 😀 A")),
        (r#"phase("bad \uZZZZ")"#, Some("bad \u{FFFD}")),
        (r#"phase("\uD83D\uDE00 ok")"#, Some("😀 ok")),
        (r#"phase("\uD83D alone")"#, Some("\u{FFFD} alone")),
        (r#"agent(`hi ${"}"} tail`)"#, Some("hi … tail")),
        (r#"agent(`hi ${"{"} tail`)"#, Some("hi … tail")),
        (r#"agent(`a ${`x ${y}`} b`)"#, Some("a … b")),
    ] {
        assert_eq!(literal_argument(source, 0).as_deref(), expected, "{source}");
    }
    let deep = format!(
        "agent(`a {}{} b`)",
        "${`".repeat(10_000),
        "`}".repeat(10_000)
    );
    assert_eq!(literal_argument(&deep, 0), None);
    let long = format!("phase(\"{}\")", "x".repeat(200));
    assert_eq!(
        literal_argument(&long, 0).map(|label| label.len()),
        Some(LABEL_LIMIT)
    );
}

#[test]
fn definition_graph_labels_operations_from_their_literal_argument() {
    let graph = definition_graph("sample", 1, "await phase(\"Start\");\nawait agent(task);");
    assert_eq!(graph["nodes"][1]["label"], "phase: Start");
    assert!(graph["nodes"][2].get("label").is_none());
}
