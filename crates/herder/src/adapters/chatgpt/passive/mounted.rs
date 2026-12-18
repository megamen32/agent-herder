use serde_json::Value;

// Text before the latest prompt belongs to another turn, even while reasoning is silent.
pub(super) fn turn(nodes: &Value) -> Option<(String, String)> {
    let rows = nodes.as_array()?;
    let index = rows
        .iter()
        .rposition(|r| r["role"] == "user" || r["accepted"].is_string())?;
    let prompt = &rows[index];
    let input = prompt["accepted"]
        .as_str()
        .or_else(|| prompt["id"].as_str())
        .filter(|id| super::super::native::check_id(id).is_ok())
        .unwrap_or_default();
    let response = rows[index + 1..]
        .iter()
        .rfind(|r| r["role"] == "assistant" || r["response"] == true);
    let text = match response {
        Some(r) => r["text"].as_str()?,
        None => "",
    };
    Some((input.to_owned(), text.to_owned()))
}

#[test]
fn latest_prompt_selects_only_its_own_reply() {
    use serde_json::json;
    for (nodes, expected) in [
        (json!([{"role":"assistant","text":"old"}]), None),
        (
            json!([{"role":"assistant","text":"old"},{"role":"user","id":"m"}]),
            Some(("m", "")),
        ),
        (
            json!([{"role":"user","id":"a"},{"accepted":"b"},{"response":true,"text":"new"}]),
            Some(("b", "new")),
        ),
        (
            json!([{"role":"user"},{"role":"assistant","text":"partial"}]),
            Some(("", "partial")),
        ),
        (json!([{"role":"user","id":"m"},{"response":true}]), None),
    ] {
        assert_eq!(turn(&nodes), expected.map(|(i, t)| (i.into(), t.into())));
    }
}
