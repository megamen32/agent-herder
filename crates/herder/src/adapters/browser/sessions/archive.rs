use super::{Config, Provider, RpcError, Sessions};
use serde_json::{Value, json};

// Only the receipt leaves the leased document. Z.ai toggles the flag, so
// never POST on a missing state or retry after a lost response.
const ARCHIVE: &str = r#"async ({id, origin, scope}) => {
    if (location.origin !== origin) return null;
    const options = {credentials:'same-origin', redirect:'error', cache:'no-store',
        signal:AbortSignal.timeout(20000)};
    const headers = {'content-type':'application/json'};
    const token = localStorage.getItem('token');
    if (token) headers.authorization = 'Bearer '+token;
    const url = '/api/v1/chats/' + encodeURIComponent(id);
    const read = async () => {
        const response = await fetch(url, {...options, headers});
        if (!response.ok) throw Error();
        return response.json();
    };
    const before = await read();
    const account = before.user_id;
    if (!account) return null;
    const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(String(account)));
    const observed = Array.from(new Uint8Array(digest), b=>b.toString(16).padStart(2,'0')).join('');
    const exact = row => location.origin === origin && !row.error && row.id === id && row.user_id === account;
    if (observed !== scope || !exact(before)) return null;
    const receipt = state => ({origin,scope,id,state});
    if (before.archived === true) return receipt('archived');
    if (before.archived !== false) return receipt('unknown');
    if (before.is_generating === true || before.async_status === 'running' ||
        ['running','pending','in_progress'].includes(before.last_run?.status)) return receipt('busy');
    const response = await fetch(url+'/archive', {...options, headers, method:'POST'});
    if (!response.ok) return receipt('unknown');
    const after = await read();
    return receipt(exact(after) && after.archived === true ? 'archived' : 'unknown');
}"#;

fn request(provider: Provider, remote: &str, scope: &str) -> Result<String, RpcError> {
    let valid = match provider {
        Provider::Zai => (12..=80).contains(&remote.len()),
        Provider::ChatGpt | Provider::DeepSeek => return Err(RpcError::Unsupported),
    };
    if !valid || !remote.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err(RpcError::Invalid);
    }
    let args = json!({"id":remote,"origin":provider.origin(),"scope":scope});
    Ok(format!(
        "/* herder.{}.archive */\n({ARCHIVE})({args})",
        provider.name()
    ))
}

fn receipt(id: &str, remote: &str, origin: &str, scope: &str, response: &Value) -> Value {
    if response["origin"] == origin && response["scope"] == scope && response["id"] == remote {
        match response["state"].as_str() {
            Some("archived") => return json!({"ok":true,"sessionId":id}),
            Some("busy") => return json!({"ok":false,"error":"conversation_busy"}),
            _ => (),
        }
    }
    json!({"ok":false,"error":"archive_outcome_unknown"})
}

impl Sessions {
    pub(in crate::adapters::browser) async fn archive(
        &mut self,
        config: &Config,
        id: &str,
    ) -> Result<Value, RpcError> {
        let (remote, _) = self
            .bound_route(config.provider, id)?
            .ok_or(RpcError::Missing)?;
        let expression = request(config.provider, &remote, &config.scope)?;
        self.anchor.verify_scope(config).await?;
        let response = self
            .anchor
            .connection()
            .evaluate(&expression)
            .await
            .unwrap_or(Value::Null);
        Ok(receipt(
            id,
            &remote,
            config.provider.origin(),
            &config.scope,
            &response,
        ))
    }
}

#[test]
fn archive_requires_native_route_and_exact_receipt() {
    let remote = "12345678-0000-4000-8000-000000000001";
    let provider = Provider::Zai;
    for bad in [
        "draft:1",
        "zai::route%3A1",
        "12345678-short",
        "12345678-0000-4000-8000-00000000000/",
    ] {
        assert_eq!(request(provider, bad, "scope"), Err(RpcError::Invalid));
    }
    assert!(request(provider, remote, "scope").is_ok());
    let origin = provider.origin();
    let mut result = json!({"origin":origin,"scope":"scope","id":remote,"state":"archived"});
    let check = |value: &Value| receipt("draft", remote, origin, "scope", value);
    assert_eq!(check(&result), json!({"ok":true,"sessionId":"draft"}));
    for field in ["id", "origin", "scope", "state"] {
        let mut other = result.clone();
        other[field] = json!("other");
        assert_eq!(check(&other)["ok"], false);
    }
    result["state"] = json!("busy");
    assert_eq!(check(&result)["error"], "conversation_busy");
    assert_eq!(check(&Value::Null)["error"], "archive_outcome_unknown");
}
