//! Structural admission shared by the merge-green recipe's two CI paths.

use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Standing {
    mode: String,
    off: bool,
    pulls: Vec<Pull>,
}

#[derive(Clone, Deserialize)]
struct Pull {
    number: u64,
    own: bool,
    base: String,
    branch: String,
    legacy: bool,
    withdrawn: bool,
    joins: Vec<u64>,
}

// Reviews, conflicts and settling can delay admission to a particular batch.
// A candidate still belongs to the standing lane before it has a reservation.
fn candidates(input: &Standing) -> Vec<u64> {
    match input.mode.as_str() {
        "check" => {}
        "merge" if !input.off => {}
        _ => return Vec::new(),
    }
    input
        .pulls
        .iter()
        .filter(|p| {
            p.own
                && p.base == "main"
                && p.branch != "integration"
                && !p.legacy
                && !p.withdrawn
                && !input.pulls.iter().any(|other| {
                    other.own && other.number != p.number && other.joins.contains(&p.number)
                })
        })
        .map(|p| p.number)
        .collect()
}

pub(super) fn decision(call: &Value) -> Result<Value, String> {
    if call["name"] != "merge-green.standing" {
        return Err("unknown decision".into());
    }
    let input: Standing = serde_json::from_value(call["args"].clone())
        .map_err(|error| format!("invalid merge-green.standing arguments: {error}"))?;
    Ok(json!(candidates(&input)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_structurally_eligible_prs_use_the_standing_lane() {
        let ready = Pull {
            number: 1,
            own: true,
            base: "main".into(),
            branch: "feature".into(),
            legacy: false,
            withdrawn: false,
            joins: vec![],
        };
        let pulls = vec![
            Pull {
                // A self-reference does not hold a PR. Keep it on this row
                // rather than inheriting it into every other owned pull.
                joins: vec![1],
                ..ready.clone()
            },
            Pull {
                number: 2,
                own: false,
                joins: vec![1],
                ..ready.clone()
            },
            Pull {
                number: 3,
                base: "parent".into(),
                ..ready.clone()
            },
            Pull {
                number: 4,
                branch: "integration".into(),
                ..ready.clone()
            },
            Pull {
                number: 5,
                legacy: true,
                ..ready.clone()
            },
            Pull {
                number: 6,
                withdrawn: true,
                joins: vec![7],
                ..ready.clone()
            },
            Pull { number: 7, ..ready },
        ];
        for (mode, off, expected) in [
            ("merge", false, vec![1]),
            ("check", false, vec![1]),
            ("check", true, vec![1]),
            ("merge", true, vec![]),
            ("off", false, vec![]),
            ("", false, vec![]),
        ] {
            assert_eq!(
                candidates(&Standing {
                    mode: mode.into(),
                    off,
                    pulls: pulls.clone()
                }),
                expected
            );
        }
    }

    #[test]
    fn workflow_decision_accepts_the_recipe_payload() {
        let call = json!({
            "name": "merge-green.standing",
            "args": { "mode": "merge", "off": false, "pulls": [
                { "number": 9, "own": true, "base": "main", "branch": "work",
                  "legacy": false, "withdrawn": false, "joins": [] }
            ] }
        });
        assert_eq!(decision(&call), Ok(json!([9])));
        assert_eq!(
            decision(&json!({"name":"old"})),
            Err("unknown decision".into())
        );
        assert!(decision(&json!({"name":"merge-green.standing"})).is_err());
    }
}
