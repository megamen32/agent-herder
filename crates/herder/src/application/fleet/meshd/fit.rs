//! Chat history that fits one meshd reply: the newest messages win.
use super::wire;
use serde_json::{json, Value};

const TEXT_LIMIT: usize = 64 * 1024;

fn shortened(message: &Value) -> Value {
    let text: String = message["text"].as_str().unwrap_or("").chars().take(TEXT_LIMIT / 4).collect();
    json!({"id":message["id"],"role":message["role"],"timestamp":message["timestamp"],"text":format!("{text}…"),"truncated":true})
}

/// Drops the oldest messages of a `session_messages` page until it fits.
pub fn messages(mut value: Value) -> Value {
    if wire::success_bytes(&value).len() <= wire::LIMIT {
        return value;
    }
    let Some(page) = value.get_mut("page").and_then(Value::as_object_mut) else { return value };
    let Some(Value::Array(all)) = page.remove("messages") else { return value };
    page.insert("complete".into(), json!(false));
    page.insert("truncated".into(), json!(true));
    let mut budget = wire::LIMIT.saturating_sub(wire::success_bytes(&value).len() + 64);
    let mut kept: Vec<Value> = Vec::new();
    for message in all.into_iter().rev() {
        let message = if kept.is_empty() && message.to_string().len() >= budget { shortened(&message) } else { message };
        let size = message.to_string().len() + 1;
        if size > budget {
            break;
        }
        budget -= size;
        kept.push(message);
    }
    kept.reverse();
    value["page"]["messages"] = Value::Array(kept);
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(sizes: &[usize]) -> Value {
        let rows: Vec<_> = sizes.iter().enumerate().map(|(i, n)| json!({"id":i,"role":"user","text":"x".repeat(*n)})).collect();
        json!({"page":{"messages":rows,"complete":true}})
    }

    #[test]
    fn a_long_chat_keeps_its_newest_messages() {
        let small = page(&[10, 10]);
        assert_eq!(messages(small.clone()), small);
        let cut = messages(page(&[60_000, 60_000, 60_000]));
        assert_eq!(cut["page"]["messages"].as_array().unwrap().len(), 2);
        assert_eq!(cut["page"]["messages"][1]["id"], 2);
        assert_eq!((&cut["page"]["complete"], &cut["page"]["truncated"]), (&json!(false), &json!(true)));
        assert!(wire::success_bytes(&cut).len() <= wire::LIMIT);
    }

    #[test]
    fn one_huge_message_is_shortened_instead_of_refused() {
        let cut = messages(page(&[10, 300_000]));
        assert_eq!(cut["page"]["messages"].as_array().unwrap().last().unwrap()["truncated"], true);
        assert!(wire::success_bytes(&cut).len() <= wire::LIMIT);
    }
}
