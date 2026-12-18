use serde_json::Value;

// Consume each visible file once. A count alone says nothing about identity.
pub(super) fn matches(snapshot: &Value) -> bool {
    let wanted = snapshot["wanted"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut shown = snapshot["shown"].as_array().cloned().unwrap_or_default();
    if wanted.len() != shown.len()
        || snapshot["expected"].as_u64().unwrap_or_default() != wanted.len() as u64
    {
        return false;
    }
    wanted.iter().all(|file| {
        let Some(index) = shown.iter().position(|item| {
            if let Some(id) = file["id"].as_str() {
                return !id.is_empty() && item["id"] == id;
            }
            file["name"].as_str().is_some_and(|s| !s.is_empty())
                && file["name"] == item["name"]
                && file["size"].is_u64()
                && file["size"] == item["size"]
                && file["mime_type"].is_string()
                && file["mime_type"] == item["mime_type"]
        }) else {
            return false;
        };
        shown.swap_remove(index);
        true
    })
}

#[test]
fn match_message_files_not_just_count() {
    use serde_json::json;
    let a = json!({"id":"file-a"});
    let b = json!({"id":"file-b"});
    let meta = json!({"name":"report.pdf","size":12,"mime_type":"application/pdf"});
    for (wanted, shown, ok) in [
        (json!([a, b]), json!([b, a]), true),
        (json!([a, b]), json!([a, a]), false),
        (json!([meta]), json!([meta]), true),
        (json!([meta]), json!([{"name":"report.pdf"}]), false),
        (json!([a]), json!([]), false),
    ] {
        assert_eq!(
            matches(
                &json!({"expected":wanted.as_array().unwrap().len(),"wanted":wanted,"shown":shown})
            ),
            ok
        );
    }
}
