//! Optional output restriction after the existing authorized message read.
use super::{catalog, CallToolResult, Value, json};

pub(crate) fn take_message_last(request: &mut catalog::Request) -> Option<usize> {
    match request { catalog::Request::Session(catalog::Session::Messages { last, .. }) => last.take(), _ => None }
}

pub(crate) fn trim_message_result(mut result: CallToolResult, last: Option<usize>) -> CallToolResult {
    let Some(last) = last else { return result };
    if result.is_error == Some(true) { return result; }
    let Some(value) = result.structured_content.as_mut() else { return result };
    let Some(page) = value.get_mut("page").and_then(Value::as_object_mut) else { return result };
    let Some(rows) = page.get_mut("messages").and_then(Value::as_array_mut) else { return result };
    if rows.len() <= last { return result; }
    let omitted = rows.len() - last;
    rows.drain(..omitted);
    page.insert("complete".into(), json!(false));
    let limitations = page.entry("limitations").or_insert_with(|| json!([]));
    if !limitations.is_array() { *limitations = Value::Array(vec![limitations.take()]); }
    limitations.as_array_mut().unwrap().push(json!(format!("Older messages omitted from this page by last: {omitted}.")));
    // RMCP mirrors structuredContent as text. Replace the mirror too; otherwise the omitted rows still consume tokens.
    result.content = CallToolResult::structured(value.clone()).content;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pure_cut_does_not_change_errors_unrelated_results_or_an_uncut_page() {
        for result in [CallToolResult::structured_error(json!({"page":{"messages":[1,2]}})),CallToolResult::structured(json!({"messages":[1,2]})),CallToolResult::structured(json!({"page":{"messages":[1]}}))] {
            let before=serde_json::to_value(&result).unwrap();
            assert_eq!(serde_json::to_value(trim_message_result(result,Some(1))).unwrap(),before);
        }
        let result=CallToolResult::structured(json!({"page":{"messages":[1,2,3],"next_cursor":"old","complete":true,"limitations":["already partial"]}}));
        let cut=trim_message_result(result,Some(2)).structured_content.unwrap();
        assert_eq!(cut["page"]["messages"],json!([2,3]));
        assert_eq!(cut["page"]["next_cursor"],"old");
        assert_eq!(cut["page"]["complete"],false);
        assert_eq!(cut["page"]["limitations"][0],"already partial");
    }
}
