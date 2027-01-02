use serde::Deserialize;
use serde_json::{json, Value};

use crate::merge_green::{should_release_members, JoinerHealth};

#[derive(Deserialize)]
struct Request {
    now_ms: i64,
    joiners: Vec<Joiner>,
}

#[derive(Deserialize)]
struct Joiner {
    created_ms: i64,
    committed_ms: i64,
    draft: bool,
    mergeable: String,
    has_failed_check: bool,
    integration_batch_failed: bool,
}

pub fn execute(args: &[String]) -> Result<Value, String> {
    const USAGE: &str = "Usage: herder merge-green release-members <json>";
    if args.len() != 2 || args[0] != "release-members" {
        return Err(USAGE.to_owned());
    }

    let request: Request = serde_json::from_str(&args[1])
        .map_err(|error| format!("{USAGE}: invalid request: {error}"))?;
    let now_ms = request.now_ms;
    let decisions = request
        .joiners
        .into_iter()
        .map(|joiner| {
            should_release_members(
                now_ms,
                &JoinerHealth {
                    created_ms: joiner.created_ms,
                    committed_ms: joiner.committed_ms,
                    draft: joiner.draft,
                    mergeable: joiner.mergeable,
                    has_failed_check: joiner.has_failed_check,
                    integration_batch_failed: joiner.integration_batch_failed,
                },
            )
        })
        .collect::<Vec<_>>();
    Ok(json!(decisions))
}

#[cfg(test)]
mod tests {
    use super::execute;
    use serde_json::json;

    #[test]
    fn cli_keeps_decision_order_for_stale_and_fresh_joiners() {
        let args = vec![
            "release-members".to_owned(),
            json!({
                "now_ms": 86_400_000,
                "joiners": [
                    {
                        "created_ms": 72_000_000,
                        "committed_ms": 72_000_000,
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "has_failed_check": true,
                        "integration_batch_failed": false
                    },
                    {
                        "created_ms": 82_800_000,
                        "committed_ms": 82_800_000,
                        "draft": false,
                        "mergeable": "MERGEABLE",
                        "has_failed_check": true,
                        "integration_batch_failed": false
                    }
                ]
            })
            .to_string(),
        ];
        assert_eq!(execute(&args).unwrap(), json!([true, false]));
    }
}
