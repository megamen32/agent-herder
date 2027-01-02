//! Project protected owner metadata to the fleet cabinet.
use herder::wire_versions::{compatibility, PEER};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub(super) fn rows(builds: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut rows = BTreeMap::new();
    for build in builds {
        if let Some(version) = build["version"].as_str() {
            let protocol = build["protocolVersion"].as_str();
            rows.insert(
                version.to_owned(),
                json!({
                    "version": version,
                    "protocolVersion": protocol,
                    "compatibility": compatibility(PEER, protocol).status(),
                }),
            );
        }
    }
    rows.into_values().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fleet_projects_builds_without_conflating_versions() {
        let local = herder::wire_versions::peer_hello();
        let data = rows([
            Value::Null,
            local.clone(),
            local,
            json!({"version":"unnegotiated"}),
        ]);
        assert_eq!(data.len(), 2);
        assert!(data.iter().any(|r| r["compatibility"] == "compatible"));
        assert!(data.iter().any(|r| r["compatibility"] == "unknown"));
    }
}
