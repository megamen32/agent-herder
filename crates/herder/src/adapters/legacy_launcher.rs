//! Compatibility with the existing TypeScript launcher's persisted inventory format.
use serde_json::Value;

fn nonempty_text(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.trim_matches(|c: char| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')).is_empty())
}

pub fn accepts_inventory(file: &Value) -> bool {
    file["inventory"].as_array().is_none_or(|rows| rows.iter().all(|row| {
        matches!(row["harness"].as_str(), Some("codex" | "zcode" | "opencode" | "fast-agent"))
            && ["sessionId", "cwd", "title"].iter().all(|k| nonempty_text(&row[*k]))
            && row.get("workspaceIdentity").is_none_or(nonempty_text)
            && ["evidenceFingerprint", "progressFingerprint"].iter().all(|k| row.get(*k).is_none_or(nonempty_text))
            && row.get("verdict").is_none_or(|v| nonempty_text(&v["reason"]))
            && row.get("assessmentFailure").is_none_or(|v| v.get("cohortId").is_none_or(nonempty_text) && ["evidenceFingerprint", "lastError"].iter().all(|k| nonempty_text(&v[*k])))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_inventory_contract_matches_ts_reader() {
        for name in ["codex", "zcode", "opencode", "fast-agent"] {
            assert!(accepts_inventory(&json!({"inventory":[{"harness":name,"sessionId":"s","cwd":"/a","title":"ok"}]})));
        }
        assert!(!accepts_inventory(&json!({"inventory":[{"harness":"other"}]})));
        assert!(!accepts_inventory(&json!({"inventory":[{"harness":"codex","sessionId":"s","cwd":"/a","title":"\u{feff}"}]})));
        assert!(accepts_inventory(&json!({"inventory":[{"harness":"codex","sessionId":"s","cwd":"/a","title":"\u{85}\u{feff}","assessmentFailure":{"evidenceFingerprint":"x","lastError":"x"}}]})));
        assert!(!accepts_inventory(&json!({"inventory":[{"harness":"codex","sessionId":"s","cwd":"/a","title":"ok","assessmentFailure":{"cohortId":"","evidenceFingerprint":"x","lastError":"x"}}]})));
        assert!(accepts_inventory(&json!({})));
    }
}
