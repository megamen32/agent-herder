//! One MCP server inside a ZCode `config.json`: `mcp.servers.<name>`, switched by `enabled`.
//!
//! The text edit itself is OpenCode's: the same JSON-with-comments tree, so the rest of the
//! file stays as it is. ZCode's schema is strict, so only its own field names are written.
use super::{Server, shape};
use crate::{
    adapters::opencode::extension_edit::{Edit, EditError, Switch, edit_switched},
    domain::extension_change::McpServer,
};
use jsonc_parser::{ParseOptions, cst::CstRootNode};
use serde_json::{Value, json};

/// The server as ZCode 4.2 writes it from its Settings → MCP page.
pub fn server_json(server: &McpServer) -> Value {
    let mut value = match &server.url {
        Some(url) => json!({"type":"http","url":url}),
        None => {
            let (program, args) = server.command.split_first().map_or(("", &[][..]), |(p, a)| (p.as_str(), a));
            let mut local = json!({"type":"stdio","command":program});
            if !args.is_empty() {
                local["args"] = json!(args);
            }
            local
        }
    };
    if !server.headers.is_empty() {
        value["headers"] = json!(server.headers);
    }
    if let Some(cwd) = &server.cwd {
        value["cwd"] = json!(cwd);
    }
    if !server.environment.is_empty() {
        value["env"] = json!(server.environment);
    }
    value
}

pub fn edit(text: &str, name: &str, edit: Edit) -> Result<Option<String>, EditError> {
    edit_switched(text, name, edit, Switch::Enabled)
}

/// The servers a file declares, reduced to what may be shown to anyone.
pub fn servers(text: &str) -> Result<Vec<Server>, EditError> {
    if text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let root = CstRootNode::parse(text, &ParseOptions::default()).map_err(|_| EditError::Unreadable)?;
    let Some(value) = root.to_serde_value() else { return Ok(Vec::new()) };
    let declared = &value["mcp"]["servers"];
    if !(declared.is_null() || declared.is_object()) {
        return Err(EditError::Unreadable);
    }
    Ok(declared
        .as_object()
        .into_iter()
        .flatten()
        .map(|(name, server)| {
            let mut row = shape(name, server["url"].as_str(), server["command"].as_str());
            // `enable` is the legacy spelling ZCode still migrates.
            row.enabled = server["enabled"].as_bool().or(server["enable"].as_bool()) != Some(false);
            row
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const CONFIG: &str = r#"{
  "mcp": {
    "servers": {
      "gptadmin": {"type": "http", "url": "https://gpt.example/mcp", "headers": {"Authorization": "Bearer t0ken"}},
      "kvm": {"command": "/opt/kvm/run", "args": ["--key", "s3cret"], "enabled": false}
    }
  },
  "plugins": {"enabledPlugins": {"a@b": true}},
  "hooks": {"enabled": false}
}
"#;

    #[test]
    fn servers_are_written_with_zcode_field_names() {
        let local = McpServer {
            command: vec!["/bin/echo-mcp".into(), "-q".into()],
            environment: BTreeMap::from([("MODE".into(), "ro".into())]),
            ..McpServer::default()
        };
        assert_eq!(
            server_json(&local),
            json!({"type":"stdio","command":"/bin/echo-mcp","args":["-q"],"env":{"MODE":"ro"}})
        );
        let remote = McpServer { url: Some("https://x.example/mcp".into()), ..McpServer::default() };
        assert_eq!(server_json(&remote), json!({"type":"http","url":"https://x.example/mcp"}));
    }

    #[test]
    fn add_off_on_remove_keep_the_rest_of_the_file() {
        let server = json!({"type":"stdio","command":"/bin/echo-mcp"});
        let added = edit(CONFIG, "echo", Edit::Put { server: &server, force: false }).unwrap().unwrap();
        let off = edit(&added, "echo", Edit::Enabled(false)).unwrap().unwrap();
        assert!(off.contains(r#""enabled": false"#) && !off.contains("disabled"), "{off}");
        assert!(!servers(&off).unwrap().iter().find(|s| s.name == "echo").unwrap().enabled);
        let on = edit(&off, "echo", Edit::Enabled(true)).unwrap().unwrap();
        assert!(servers(&on).unwrap().iter().find(|s| s.name == "echo").unwrap().enabled);
        let removed = edit(&on, "echo", Edit::Remove).unwrap().unwrap();
        assert_eq!(servers(&removed).unwrap().len(), 2);
        for kept in [r#""hooks": {"enabled": false}"#, r#""a@b": true"#, "Bearer t0ken", "s3cret"] {
            assert!(removed.contains(kept), "{kept}:\n{removed}");
        }
        assert_eq!(edit(CONFIG, "kvm", Edit::Enabled(false)).unwrap(), None);
    }

    #[test]
    fn listing_hides_headers_and_arguments() {
        let rows = servers(CONFIG).unwrap();
        assert_eq!(rows[0].target.as_deref(), Some("https://gpt.example"));
        assert_eq!((rows[1].target.as_deref(), rows[1].enabled), (Some("run"), false));
        let shown = format!("{rows:?}");
        assert!(!shown.contains("t0ken") && !shown.contains("s3cret") && !shown.contains("/mcp"), "{shown}");
        assert_eq!(servers("").unwrap(), Vec::new());
        assert_eq!(servers(r#"{"mcp":{"servers":[]}}"#), Err(EditError::Unreadable));
    }
}
