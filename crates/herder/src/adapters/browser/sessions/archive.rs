use super::{Config, Provider, RpcError, Sessions};
use serde_json::{Value, json};

// Only the receipt leaves the leased document. Z.ai toggles the flag, so
// never POST on a missing state or retry after a lost response.
const ARCHIVE: &str = r#"async ({id, origin, scope, chatgpt}) => {
    if (location.origin !== origin) return null;
    const options = {credentials:'same-origin', redirect:'error', cache:'no-store',
        signal:AbortSignal.timeout(20000)};
    const read = async (path, headers) => {
        const response = await fetch(path, {...options, headers});
        if (!response.ok) throw Error();
        return response.json();
    };
    const headers = {'content-type':'application/json'};
    const auth = chatgpt ? await read('/api/auth/session', {}) : null;
    const token = chatgpt ? auth.accessToken : localStorage.getItem('token');
    if (token) headers.authorization = 'Bearer '+token;
    if (chatgpt) {
        if (!token || !auth.account?.id) return null;
        headers['chatgpt-account-id'] = auth.account.id;
    }
    const url = (chatgpt ? '/backend-api/conversation/' : '/api/v1/chats/') + encodeURIComponent(id);
    const before = await read(url, headers);
    const account = chatgpt ? auth.account.id : before.user_id;
    if (!account) return null;
    const digest = await crypto.subtle.digest('SHA-256', new TextEncoder().encode(String(account)));
    const observed = Array.from(new Uint8Array(digest), b=>b.toString(16).padStart(2,'0')).join('');
    const exact = row => location.origin === origin && !row.error && (chatgpt
        ? row.conversation_id === id : row.id === id && row.user_id === account);
    if (observed !== scope || !exact(before)) return null;
    const flag = chatgpt ? 'is_archived' : 'archived';
    const receipt = state => ({origin,scope,id,state});
    if (before[flag] === true) return receipt('archived');
    if (!chatgpt && before.archived !== false) return receipt('unknown');
    if (before.is_generating === true || before.async_status === 'running' ||
        ['running','pending','in_progress'].includes(before.last_run?.status)) return receipt('busy');
    if (chatgpt && (await read('/api/auth/session', {})).account?.id !== account) return null;
    const response = await fetch(chatgpt ? url : url+'/archive', {...options,headers,
        method:chatgpt ? 'PATCH' : 'POST',body:chatgpt ? JSON.stringify({is_archived:true}) : undefined});
    if (!response.ok) return receipt('unknown');
    const after = await read(url, headers);
    return receipt(exact(after) && after[flag] === true ? 'archived' : 'unknown');
}"#;

fn request(provider: Provider, remote: &str, scope: &str) -> Result<String, RpcError> {
    let valid = match provider {
        Provider::ChatGpt => remote.split_once('-').is_some_and(|(prefix, suffix)| {
            prefix.len() == 8
                && prefix.bytes().all(|b| b.is_ascii_hexdigit())
                && (20..=75).contains(&suffix.len())
        }),
        Provider::Zai => (12..=80).contains(&remote.len()),
        Provider::DeepSeek => return Err(RpcError::Unsupported),
    };
    if !valid || !remote.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
        return Err(RpcError::Invalid);
    }
    let args = json!({"id":remote,"origin":provider.origin(),"scope":scope,"chatgpt":provider==Provider::ChatGpt});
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
    for provider in [Provider::Zai, Provider::ChatGpt] {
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
}
