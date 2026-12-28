use super::*;

#[allow(dead_code)]
pub(super) fn validate_managed_descriptor(
    origin: &Url,
    target: &str,
    discovered: &Value,
) -> Result<ManagedDescriptor, &'static str> {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    if origin.scheme() != "https"
        && !(cfg!(test) && origin.scheme() == "http" && origin.host_str() == Some("127.0.0.1"))
    {
        return Err("gptadmin_invalid_discovery");
    }
    let parts: Vec<_> = target.split(':').collect();
    if parts.len() != 4
        || parts[0] != "mcp"
        || parts[1] != "shell"
        || parts[2].is_empty()
        || parts[3].is_empty()
        || parts[2..]
            .iter()
            .any(|s| s.chars().any(|c| c.is_control() || c.is_whitespace()))
    {
        return Err("gptadmin_invalid_target");
    }
    let rows = discovered
        .get("servers")
        .and_then(Value::as_array)
        .ok_or("gptadmin_invalid_discovery")?;
    if rows.len() != 1 {
        return Err("gptadmin_invalid_discovery");
    }
    let mut matching = rows
        .iter()
        .filter(|row| row["server_id"].as_str() == Some(target));
    let row = matching.next().ok_or("gptadmin_invalid_discovery")?;
    if matching.next().is_some()
        || row
            .pointer("/meta/parent_server_id")
            .and_then(Value::as_str)
            != Some(format!("shell:{}", parts[2]).as_str())
        || row.pointer("/meta/child_ref").and_then(Value::as_str) != Some(parts[3])
    {
        return Err("gptadmin_invalid_discovery");
    }
    let descriptor = &row["managed_connection"];
    let expected = format!("/connection/bound.{}/mcp", URL_SAFE_NO_PAD.encode(target));
    let binding = descriptor["binding_generation"]
        .as_str()
        .ok_or("gptadmin_invalid_discovery")?;
    if descriptor["target"].as_str() != Some(target)
        || descriptor["endpoint"].as_str() != Some(&expected)
        || binding.len() != 64
        || !binding
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err("gptadmin_invalid_discovery");
    }
    let endpoint = origin
        .join(&expected)
        .map_err(|_| "gptadmin_invalid_discovery")?;
    if endpoint.origin() != origin.origin() {
        return Err("gptadmin_invalid_discovery");
    }
    let mut binding = HeaderValue::from_str(binding).map_err(|_| "gptadmin_invalid_discovery")?;
    binding.set_sensitive(true);
    Ok(ManagedDescriptor { endpoint, binding })
}
