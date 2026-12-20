//! Pure GPTAdmin MCP selection for native `session/create`.
//!
//! Mirrors `configuredGptAdminMcp` in `src/adapters/zcode-gptadmin-mcp.ts`.
//! The input is the native directory response; the output is the `mcpServers`
//! list for the create request. Scope is selected before eligibility, so a
//! disabled workspace override never falls back to a user's managed gateway.

use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Value, json};

const DIRECTORY_INVALID: &str = "ZCode MCP directory response invalid";
const SCOPE_AMBIGUOUS: &str = "ZCode GPTAdmin MCP scope ambiguous";
const CONFIG_INVALID: &str = "ZCode GPTAdmin MCP configuration invalid";
const OAUTH_UNSUPPORTED: &str =
    "ZCode GPTAdmin OAuth binding requires a supported native auth resolver";
const ORIGIN_INVALID: &str = "ZCode GPTAdmin MCP origin invalid";
const HEADERS_INVALID: &str = "ZCode GPTAdmin MCP headers invalid";
const PROTOCOL_INVALID: &str = "ZCode GPTAdmin MCP protocol invalid";
const TIMEOUT_INVALID: &str = "ZCode GPTAdmin MCP timeout invalid";

const GATEWAY: &str = "gptadmin";
const MAX_SERVERS: usize = 128;
const MAX_NAME: usize = 128;
const MAX_HEADERS: usize = 32;
const MAX_HEADER_VALUE: usize = 8192;
const MAX_TIMEOUT_MS: u64 = 120_000;
const PROTOCOLS: [&str; 3] = ["legacy", "auto", "2026-07-28"];

fn managed_url_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| {
        Regex::new(
            r"^https://[a-z0-9-]+\.t\.gptadmin\.bezrabotnyi\.com/connection/[a-z0-9][a-z0-9-]{0,255}/mcp$",
        )
        .expect("static managed connection pattern")
    })
}

/// A managed connection is a gateway URL with no userinfo, port, query or fragment.
fn managed(config: Option<&Value>) -> bool {
    config
        .and_then(|config| config.get("url"))
        .and_then(Value::as_str)
        .is_some_and(|url| managed_url_pattern().is_match(url))
}

fn is_control(c: char) -> bool {
    c <= '\u{1f}' || c == '\u{7f}'
}

/// A row is usable only with a bounded name free of ASCII control characters.
fn usable_name(row: &Value) -> Option<&str> {
    row.get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty() && name.len() <= MAX_NAME && !name.chars().any(is_control))
}

fn scope_of(row: &Value) -> Option<&str> {
    row.get("scope").and_then(Value::as_str)
}

/// User rows are visible everywhere; workspace rows only for their exact project path.
fn in_scope(row: &Value, workspace: &str) -> bool {
    match scope_of(row) {
        Some("user") => true,
        Some("workspace") => row.get("projectPath").and_then(Value::as_str) == Some(workspace),
        _ => false,
    }
}

fn https_origin(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    !authority.is_empty() && !authority.contains('@') && !url.contains('#')
}

fn has_line_break(text: &str) -> bool {
    text.contains(['\r', '\n'])
}

fn headers(value: Option<&Value>) -> Result<Vec<Value>, &'static str> {
    let map = value.and_then(Value::as_object).ok_or(HEADERS_INVALID)?;
    if map.len() > MAX_HEADERS {
        return Err(HEADERS_INVALID);
    }
    map.iter()
        .map(|(name, value)| {
            let text = value
                .as_str()
                .filter(|text| text.len() <= MAX_HEADER_VALUE && !has_line_break(text));
            match text {
                Some(text) if !name.is_empty() && !has_line_break(name) => {
                    Ok(json!({"name": name, "value": text}))
                }
                _ => Err(HEADERS_INVALID),
            }
        })
        .collect()
}

/// Builds one native MCP entry from an eligible managed or gateway row.
fn server(name: &str, config: &Value, gateway: bool) -> Result<Value, &'static str> {
    let allowed: &[&str] = if gateway { &["http", "sse"] } else { &["http"] };
    let kind = config.get("type").and_then(Value::as_str);
    let url = config.get("url").and_then(Value::as_str);
    let (Some(kind), Some(url)) = (kind, url) else {
        return Err(CONFIG_INVALID);
    };
    if !allowed.contains(&kind) {
        return Err(CONFIG_INVALID);
    }
    // Any present oauth value (even null) is a semantic the header caller cannot honour.
    if config.get("oauth").is_some() {
        return Err(OAUTH_UNSUPPORTED);
    }
    if !https_origin(url) {
        return Err(ORIGIN_INVALID);
    }
    let mut entry = json!({
        "name": name,
        "type": kind,
        "url": url,
        "headers": headers(config.get("headers"))?,
        "isolation": "session",
    });
    if let Some(protocol) = config.get("protocolVersion") {
        if !protocol.as_str().is_some_and(|p| PROTOCOLS.contains(&p)) {
            return Err(PROTOCOL_INVALID);
        }
        entry["protocolVersion"] = protocol.clone();
    }
    if let Some(timeout) = config.get("timeoutMs") {
        if !timeout
            .as_u64()
            .is_some_and(|t| (1..=MAX_TIMEOUT_MS).contains(&t))
        {
            return Err(TIMEOUT_INVALID);
        }
        entry["timeoutMs"] = timeout.clone();
    }
    Ok(entry)
}

/// Chooses at most one row for a lowercase name group, then validates it.
fn select_group(key: &str, members: &[&Value]) -> Result<Option<Value>, &'static str> {
    let gateway = key == GATEWAY;
    if !gateway && !members.iter().any(|row| managed(row.get("config"))) {
        return Ok(None);
    }
    let own: Vec<&Value> = members
        .iter()
        .copied()
        .filter(|row| scope_of(row) == Some("workspace"))
        .collect();
    let pool = if own.is_empty() {
        members
            .iter()
            .copied()
            .filter(|row| scope_of(row) == Some("user"))
            .collect()
    } else {
        own
    };
    let [row] = pool.as_slice() else {
        return Err(SCOPE_AMBIGUOUS);
    };
    if row.get("enabled") != Some(&Value::Bool(true)) {
        return Ok(None);
    }
    let config = row.get("config");
    if !gateway && !managed(config) {
        return Ok(None);
    }
    let config = config.ok_or(CONFIG_INVALID)?;
    let name = usable_name(row).ok_or(CONFIG_INVALID)?;
    server(name, config, gateway).map(Some)
}

/// Returns the `mcpServers` entries for a create request in `workspace`.
pub fn gptadmin_mcp_servers(
    directory: &Value,
    workspace: &str,
) -> Result<Vec<Value>, &'static str> {
    let records = directory
        .get("servers")
        .and_then(Value::as_array)
        .filter(|records| records.len() <= MAX_SERVERS)
        .ok_or(DIRECTORY_INVALID)?;
    let mut groups: Vec<(String, Vec<&Value>)> = Vec::new();
    for row in records {
        let Some(name) = usable_name(row) else {
            continue;
        };
        if !in_scope(row, workspace) {
            continue;
        }
        let key = name.to_lowercase();
        match groups.iter_mut().find(|(existing, _)| *existing == key) {
            Some((_, members)) => members.push(row),
            None => groups.push((key, vec![row])),
        }
    }
    let mut servers = Vec::new();
    for (key, members) in &groups {
        if let Some(server) = select_group(key, members)? {
            servers.push(server);
        }
    }
    Ok(servers)
}

#[cfg(test)]
mod tests {
    use super::*;

    const WORKSPACE: &str = "/w";
    const MANAGED: &str = "https://acme.t.gptadmin.bezrabotnyi.com/connection/abc-1/mcp";
    const PLAIN: &str = "https://mcp.example.com/mcp";

    fn row(name: &str, scope: &str, enabled: bool, config: Value) -> Value {
        json!({"name": name, "scope": scope, "projectPath": WORKSPACE, "enabled": enabled, "config": config})
    }

    fn http(url: &str) -> Value {
        json!({"type": "http", "url": url, "headers": {}})
    }

    fn directory(rows: Vec<Value>) -> Value {
        json!({"servers": rows})
    }

    fn gateway(url: &str, config_patch: Value) -> Value {
        let mut config = http(url);
        for (key, value) in config_patch.as_object().unwrap() {
            config[key] = value.clone();
        }
        config
    }

    #[test]
    fn selects_gateway_rows_by_scope_and_eligibility() {
        let ok = |name: &str| json!({"name": name, "type": "http", "url": PLAIN, "headers": [], "isolation": "session"});
        let cases: Vec<(&str, Value, Result<Vec<Value>, &str>)> = vec![
            (
                "enabled user gateway",
                directory(vec![row("gptadmin", "user", true, http(PLAIN))]),
                Ok(vec![ok("gptadmin")]),
            ),
            (
                "disabled workspace override does not fall back to user row",
                directory(vec![
                    row("gptadmin", "user", true, http(PLAIN)),
                    row("gptadmin", "workspace", false, http(PLAIN)),
                ]),
                Ok(vec![]),
            ),
            (
                "workspace row for another project is ignored",
                directory(vec![
                    json!({"name": "gptadmin", "scope": "workspace", "projectPath": "/other", "enabled": true, "config": http(PLAIN)}),
                ]),
                Ok(vec![]),
            ),
            (
                "two user rows are ambiguous",
                directory(vec![
                    row("gptadmin", "user", true, http(PLAIN)),
                    row("GPTADMIN", "user", true, http(PLAIN)),
                ]),
                Err(SCOPE_AMBIGUOUS),
            ),
            (
                "workspace row wins over user row of the same name in any case",
                directory(vec![
                    row(
                        "GPTAdmin",
                        "user",
                        true,
                        http("https://old.example.com/mcp"),
                    ),
                    row("gptadmin", "workspace", true, http(PLAIN)),
                ]),
                Ok(vec![
                    json!({"name": "gptadmin", "type": "http", "url": PLAIN, "headers": [], "isolation": "session"}),
                ]),
            ),
            (
                "non-gateway without a managed URL is skipped",
                directory(vec![row("other", "user", true, http(PLAIN))]),
                Ok(vec![]),
            ),
            (
                "non-gateway managed URL is accepted as http",
                directory(vec![row("acme", "user", true, http(MANAGED))]),
                Ok(vec![
                    json!({"name": "acme", "type": "http", "url": MANAGED, "headers": [], "isolation": "session"}),
                ]),
            ),
            (
                "non-gateway managed URL with sse is rejected",
                directory(vec![row(
                    "acme",
                    "user",
                    true,
                    json!({"type": "sse", "url": MANAGED, "headers": {}}),
                )]),
                Err(CONFIG_INVALID),
            ),
            (
                "gateway sse is allowed",
                directory(vec![row(
                    "gptadmin",
                    "user",
                    true,
                    json!({"type": "sse", "url": PLAIN, "headers": {}}),
                )]),
                Ok(vec![
                    json!({"name": "gptadmin", "type": "sse", "url": PLAIN, "headers": [], "isolation": "session"}),
                ]),
            ),
            (
                "enabled gateway without config is rejected",
                directory(vec![
                    json!({"name": "gptadmin", "scope": "user", "enabled": true}),
                ]),
                Err(CONFIG_INVALID),
            ),
            (
                "oauth present even as null is rejected",
                directory(vec![row(
                    "gptadmin",
                    "user",
                    true,
                    gateway(PLAIN, json!({"oauth": null})),
                )]),
                Err(OAUTH_UNSUPPORTED),
            ),
            (
                "non-https origin is rejected",
                directory(vec![row(
                    "gptadmin",
                    "user",
                    true,
                    http("http://mcp.example.com/mcp"),
                )]),
                Err(ORIGIN_INVALID),
            ),
            (
                "userinfo in origin is rejected",
                directory(vec![row(
                    "gptadmin",
                    "user",
                    true,
                    http("https://user@mcp.example.com/mcp"),
                )]),
                Err(ORIGIN_INVALID),
            ),
            (
                "header value with a line break is rejected",
                directory(vec![row(
                    "gptadmin",
                    "user",
                    true,
                    gateway(PLAIN, json!({"headers": {"x-a": "1\r\nx-b: 2"}})),
                )]),
                Err(HEADERS_INVALID),
            ),
            (
                "non-object headers are rejected",
                directory(vec![row(
                    "gptadmin",
                    "user",
                    true,
                    gateway(PLAIN, json!({"headers": []})),
                )]),
                Err(HEADERS_INVALID),
            ),
            (
                "unknown protocol version is rejected",
                directory(vec![row(
                    "gptadmin",
                    "user",
                    true,
                    gateway(PLAIN, json!({"protocolVersion": "2030-01-01"})),
                )]),
                Err(PROTOCOL_INVALID),
            ),
            (
                "zero timeout is rejected",
                directory(vec![row(
                    "gptadmin",
                    "user",
                    true,
                    gateway(PLAIN, json!({"timeoutMs": 0})),
                )]),
                Err(TIMEOUT_INVALID),
            ),
            (
                "timeout above the cap is rejected",
                directory(vec![row(
                    "gptadmin",
                    "user",
                    true,
                    gateway(PLAIN, json!({"timeoutMs": 120001})),
                )]),
                Err(TIMEOUT_INVALID),
            ),
            (
                "timeout at the cap is kept",
                directory(vec![row(
                    "gptadmin",
                    "user",
                    true,
                    gateway(PLAIN, json!({"timeoutMs": 120000})),
                )]),
                Ok(vec![
                    json!({"name": "gptadmin", "type": "http", "url": PLAIN, "headers": [], "isolation": "session", "timeoutMs": 120000}),
                ]),
            ),
            (
                "control characters in names are skipped",
                directory(vec![row("gpt\u{7}admin", "user", true, http(PLAIN))]),
                Ok(vec![]),
            ),
            (
                "missing servers key is invalid",
                json!({}),
                Err(DIRECTORY_INVALID),
            ),
        ];
        for (name, input, expected) in cases {
            assert_eq!(gptadmin_mcp_servers(&input, WORKSPACE), expected, "{name}");
        }
    }

    #[test]
    fn directory_size_is_bounded() {
        let rows: Vec<Value> = (0..=MAX_SERVERS)
            .map(|i| row(&format!("s{i}"), "user", false, http(PLAIN)))
            .collect();
        assert_eq!(
            gptadmin_mcp_servers(&directory(rows), WORKSPACE),
            Err(DIRECTORY_INVALID)
        );
    }

    #[test]
    fn managed_connection_urls_are_exact() {
        let cases = [
            (MANAGED, true),
            (
                "https://acme.t.gptadmin.bezrabotnyi.com/connection/abc/mcp",
                true,
            ),
            (
                "https://ACME.t.gptadmin.bezrabotnyi.com/connection/abc/mcp",
                false,
            ),
            (
                "https://acme.t.gptadmin.bezrabotnyi.com:443/connection/abc/mcp",
                false,
            ),
            (
                "https://acme.t.gptadmin.bezrabotnyi.com/connection/abc/mcp?x=1",
                false,
            ),
            (
                "https://acme.t.gptadmin.bezrabotnyi.com/connection/abc/mcp#f",
                false,
            ),
            (
                "https://acme.t.gptadmin.bezrabotnyi.com/connection/-abc/mcp",
                false,
            ),
            (
                "https://acme.t.gptadmin.bezrabotnyi.com/connection/abc/other",
                false,
            ),
            (
                "https://u@acme.t.gptadmin.bezrabotnyi.com/connection/abc/mcp",
                false,
            ),
        ];
        for (url, expected) in cases {
            assert_eq!(managed(Some(&json!({"url": url}))), expected, "{url}");
        }
        assert!(!managed(None));
    }
}
