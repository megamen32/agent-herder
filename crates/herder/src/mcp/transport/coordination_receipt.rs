//! Only the successful write receipt is shortened; stored letters and reads remain full.
use super::{CallToolResult, Value, json};
use rmcp::model::ContentBlock;

fn compact(value: &mut Value, tool: &str) {
    match tool {
        "mailbox_post" => {
            if let Some(post) = value.get_mut("post").and_then(Value::as_object_mut) {
                post.remove("text");
            }
            if let Some(work) = value.get_mut("freeWork").and_then(Value::as_object_mut)
                && let Some(items) = work.get("items").and_then(Value::as_array)
            {
                let ids: Vec<Value> = items
                    .iter()
                    .filter_map(|item| item.get("id").filter(|id| id.is_string()).cloned())
                    .take(5)
                    .collect();
                work.remove("items");
                work.insert("ids".into(), json!(ids));
                work.insert("how".into(), json!("goal_list shows them"));
            }
        }
        "goal_set" => {
            for key in ["goal", "task"] {
                if let Some(goal) = value.get_mut(key).and_then(Value::as_object_mut) {
                    for field in ["text", "check", "todos", "planPoints"] {
                        goal.remove(field);
                    }
                }
            }
        }
        _ => {}
    }
}

pub(crate) fn compact_coordination_receipt(
    mut result: CallToolResult,
    tool: &str,
) -> CallToolResult {
    if !matches!(tool, "mailbox_post" | "goal_set") || result.is_error == Some(true) {
        return result;
    }
    let Some(value) = result.structured_content.as_mut() else {
        return result;
    };
    // Replace exactly the structured text mirror, not separate warning blocks or metadata.
    let original = value.to_string();
    compact(value, tool);
    let short = value.to_string();
    for content in &mut result.content {
        if let ContentBlock::Text(text) = content
            && text.text == original
        {
            text.text = short.clone();
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compact_only_echoes_and_keep_every_warning_and_receipt_field() {
        let post = json!({"topic":"t","post":{"id":"id","seq":2,"to":["b"],"replyTo":1,"tag":"question","text":"long","warning":"inner"},"duplicate":false,"wakes":["b"],"asleep":["c"],"mayWait":"wait","wake":{"ask":"bind"},"tags":{"ignored":["bad"]},"freeWork":{"total":7,"items":(0..7).map(|i| json!({"id":format!("t{i}"),"text":"long","check":"long"})).collect::<Vec<_>>(),"how":"long"},"warning":"outer"});
        let mut result = CallToolResult::structured(post.clone());
        result.content.push(ContentBlock::text("separate warning"));
        let result = compact_coordination_receipt(result, "mailbox_post");
        let mut expected = post;
        expected["post"].as_object_mut().unwrap().remove("text");
        expected["freeWork"] =
            json!({"total":7,"ids":["t0","t1","t2","t3","t4"],"how":"goal_list shows them"});
        assert_eq!(result.structured_content.as_ref(), Some(&expected));
        assert_eq!(
            result.content[0].as_text().unwrap().text,
            expected.to_string()
        );
        assert_eq!(
            result.content[1].as_text().unwrap().text,
            "separate warning"
        );
        let goal = json!({"task":{"id":"id","topic":"t","state":"active","text":"long","check":"long","todos":["long"],"note":"proof"},"heldBy":"b","hint":"warning","changed":true});
        let mut expected = goal.clone();
        for key in ["text", "check", "todos"] {
            expected["task"].as_object_mut().unwrap().remove(key);
        }
        assert_eq!(
            compact_coordination_receipt(CallToolResult::structured(goal.clone()), "goal_set")
                .structured_content,
            Some(expected)
        );
        let error = CallToolResult::structured_error(goal.clone());
        assert_eq!(
            compact_coordination_receipt(error.clone(), "goal_set"),
            error
        );
        let read = CallToolResult::structured(goal);
        assert_eq!(
            compact_coordination_receipt(read.clone(), "goal_list"),
            read
        );
    }
}
