//! Compatibility with the existing TypeScript launcher's persisted inventory format.
use serde_json::Value;

pub fn accepts_inventory(file: &Value) -> bool {
    file["inventory"].as_array().is_none_or(|rows| rows.iter().all(|row| {
        matches!(row["harness"].as_str(), Some("codex" | "zcode" | "opencode" | "fast-agent"))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn legacy_inventory_contract_matches_ts_reader() {
        for name in ["codex", "zcode", "opencode", "fast-agent"] {
            assert!(accepts_inventory(&json!({"inventory":[{"harness":name}]})));
        }
        assert!(!accepts_inventory(&json!({"inventory":[{"harness":"other"}]})));
        assert!(accepts_inventory(&json!({})));
    }
}
