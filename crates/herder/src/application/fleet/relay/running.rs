//! Which job a still running answer of the hub names. The hub writes it in several shapes; the shape of a call that is
//! returned as it stands has the id only inside the code it proposes (`next_call`).
use super::*;

const WAIT: &str = "return await mcp.tasks.wait(";

/// Pure: the arguments of `job` that read the running call of `row`; `None` when the row names no job.
/// The proposed code is never run: only the task id is taken out of it, and only out of the exact call to wait for it.
pub(super) fn job_args(row: &Value) -> Option<Value> {
    let proposed = row
        .pointer("/next_call/arguments/code")
        .and_then(Value::as_str)
        .and_then(|code| code.trim().strip_prefix(WAIT))
        .and_then(|rest| rest.trim_end_matches(';').strip_suffix(')'))
        .and_then(|args| serde_json::from_str::<Value>(args).ok());
    let named = ["job_id", "id", "task_id"].iter().find_map(|key| row[*key].as_str()).map(|id| (id, row));
    let (id, source) = named.or_else(|| {
        [proposed.as_ref(), row.pointer("/wait/args")]
            .into_iter()
            .flatten()
            .find_map(|args| args["taskId"].as_str().map(|id| (id, args)))
    })?;
    let mut args = json!({"id":id,"detail":"full"});
    if let Some(owner) = source["owner_target"].as_str() {
        args["owner_target"] = json!(owner);
    }
    Some(args)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_the_job_a_running_answer_names() {
        let code = |code: &str| json!({"status":"running","next_call":{"name":"ro","arguments":{"code":code}}});
        let args = r#"{"owner_endpoint":"https://owner.example","owner_target":"shell:h","taskId":"ot1.a"}"#;
        let by_id = |id: &str| Some(json!({"id":id,"detail":"full"}));
        let owned = |id: &str| Some(json!({"id":id,"detail":"full","owner_target":"shell:h"}));
        for (name, row, expected) in [
            ("a job with its owner", json!({"job_id":"j","owner_target":"shell:h"}), owned("j")),
            ("an older name", json!({"id":"j"}), by_id("j")),
            ("a task", json!({"task_id":"ot1.a"}), by_id("ot1.a")),
            ("the id only in the proposed code", code(&format!("return await mcp.tasks.wait({args})")), owned("ot1.a")),
            ("the same with a semicolon", code(&format!("return await mcp.tasks.wait({args});")), owned("ot1.a")),
            ("the id only in the wait", json!({"wait":{"call":"mcp.tasks.wait","args":{"owner_target":"shell:h","taskId":"ot1.b"}}}), owned("ot1.b")),
            ("a wait that names no owner", json!({"wait":{"call":"mcp.tasks.wait","args":{"taskId":"ot1.b"}}}), by_id("ot1.b")),
            ("another call is no job", code(&format!("return await mcp.tasks.cancel({args})")), None),
            ("a broken call", code("return await mcp.tasks.wait({\"taskId\":)"), None),
            ("a wait for nothing", code("return await mcp.tasks.wait({})"), None),
            ("no job at all", json!({"status":"running"}), None),
        ] {
            assert_eq!(job_args(&row), expected, "{name}");
        }
    }
}
