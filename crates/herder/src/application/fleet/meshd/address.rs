//! A Herder address on the existing roster-authenticated meshd service.
use super::wire::{is_endpoint_id, MeshdFailure, SERVICE};
#[cfg(any(unix, test))]
use serde_json::Value;

/// Non-mesh inputs belong to the existing HTTP adapter. A malformed mesh
/// address is an error, never a request to use an HTTP or relay fallback.
pub fn parse(input: &str) -> Result<Option<&str>, MeshdFailure> {
    let input = input.trim();
    if !input
        .split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("mesh"))
    {
        return Ok(None);
    }
    let (key, service) = input
        .strip_prefix("mesh://")
        .and_then(|tail| tail.split_once('/'))
        .ok_or(MeshdFailure::Refused("invalid_mesh_address"))?;
    if service != SERVICE || !is_endpoint_id(key) {
        return Err(MeshdFailure::Refused("invalid_mesh_address"));
    }
    Ok(Some(key))
}

/// Advertise only the local daemon's own key, when it is on its roster.
#[cfg(any(unix, test))]
pub(super) fn from_status(status: u16, body: &Value) -> Option<String> {
    let key = body["node_id"].as_str().filter(|key| is_endpoint_id(key))?;
    let roster = body["roster"]["nodes"].as_array()?;
    (status == 200 && roster.iter().any(|node| node["node_id"] == key))
        .then(|| format!("mesh://{key}/{SERVICE}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const KEY: &str = "ab56f645792b4e4a0c93745ba5b252f468087b8087447ec06d975e62e1b94504";

    #[test]
    fn only_a_canonical_key_and_the_herder_service_select_mesh() {
        let address = format!("mesh://{KEY}/herder");
        assert_eq!(parse(&address), Ok(Some(KEY)));
        assert_eq!(parse("https://example.test/mcp"), Ok(None));
        for invalid in [
            format!("mesh://{KEY}/other"),
            format!("{address}?path=/mcp"),
            format!("Mesh://{KEY}/herder"),
            format!("mesh://user@{KEY}/herder"),
            "mesh://server-100/herder".into(),
        ] {
            assert_eq!(
                parse(&invalid),
                Err(MeshdFailure::Refused("invalid_mesh_address"))
            );
        }
    }

    #[test]
    fn uses_the_daemons_key_but_not_another_roster_members_key() {
        let mut status = json!({"node_id": KEY, "roster": {"nodes": [{"node_id": KEY}]}});
        assert_eq!(
            from_status(200, &status).unwrap(),
            format!("mesh://{KEY}/herder")
        );
        assert_eq!(from_status(503, &status), None);
        status["roster"]["nodes"][0]["node_id"] = json!("a".repeat(64));
        assert_eq!(from_status(200, &status), None);
        status["node_id"] = json!(null);
        assert_eq!(from_status(200, &status), None);
    }
}
