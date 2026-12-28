//! Pure request validation and `createSession` / `renameTask` argument shapes.
//!
//! Mirrors the argument construction in `ZcodeAdapter.createSession` and
//! `callTask("renameTask", ...)` in `src/adapters/zcode.ts`. The AHAP runner
//! always creates `build` mode without full access, so no `setMode` step exists here.

use serde_json::{Value, json};

const INVALID: &str = "invalid ZCode create request";
const MAX_KEY: usize = 4096;
const MAX_TITLE: usize = 4096;
const MAX_SPECIFICATION: usize = 16 * 1024;
const HEALTH_TOOLS: [&str; 6] = ["Bash", "Read", "Edit", "Write", "Glob", "Grep"];

fn plain(value: &str, max: usize) -> bool {
    !value.trim().is_empty()
        && value.len() <= max
        && !value.chars().any(|c| c <= '\u{1f}' || c == '\u{7f}')
}

/// Absolute, with no empty, `.` or `..` segments and no trailing slash except "/".
/// Native workspace identity compares exact strings, so only a canonical path is accepted.
fn canonical_workspace(path: &str) -> bool {
    path.starts_with('/')
        && !path.contains("//")
        && (path == "/"
            || (!path.ends_with('/') && !path.split('/').any(|s| s == "." || s == "..")))
        && plain(path, usize::MAX)
}

/// Validates before any transport call. A failure here is always "not sent".
pub fn validate_request(
    workspace: &str,
    request_key: &str,
    title: &str,
    specification: &str,
) -> Result<(), &'static str> {
    if canonical_workspace(workspace)
        && plain(request_key, MAX_KEY)
        && plain(title, MAX_TITLE)
        && specification.len() <= MAX_SPECIFICATION
    {
        Ok(())
    } else {
        Err(INVALID)
    }
}

pub struct SessionRequest<'a> {
    pub workspace: &'a str,
    /// The project root exactly as registered: ZCode compares `workspacePath` with it literally.
    pub project_root: &'a str,
    pub request_key: &'a str,
    pub title: &'a str,
    pub project_id: &'a str,
    pub mcp_servers: &'a [Value],
    pub model: Option<&'a Value>,
}

/// The `createSession` argument object. The specification is never a prompt and never sent.
pub fn session_args(request: &SessionRequest<'_>) -> Value {
    let mut args = json!({
        "workspacePath": request.project_root,
        "workspaceIdentity": request.workspace,
        "workspaceKey": request.workspace,
        "projectId": request.project_id,
        "sessionTraceId": request.request_key,
        "mode": "build",
        "persistence": "deferred",
    });
    if !request.mcp_servers.is_empty() {
        args["mcpServers"] = Value::Array(request.mcp_servers.to_vec());
    }
    if let Some(model) = request.model {
        args["model"] = model.clone();
        if let Some(level) = model.pointer("/options/reasoningLevel") {
            args["thoughtLevel"] = level.clone();
        }
    }
    if request.title.starts_with("health_") {
        args["toolAllowlist"] = json!(HEALTH_TOOLS);
    }
    args
}

/// The `renameTask` argument object for a confirmed native session.
pub fn rename_args(workspace: &str, session_id: &str, title: &str) -> Value {
    json!({
        "workspacePath": workspace,
        "workspaceIdentity": workspace,
        "workspaceKey": workspace,
        "taskId": session_id,
        "title": title,
    })
}

/// The native session ID from a create response. A nested `session` object wins when it is non-empty.
pub fn session_id(payload: &Value) -> Option<&str> {
    let nested = payload
        .get("session")
        .filter(|session| session.as_object().is_some_and(|object| !object.is_empty()));
    let source = nested.unwrap_or(payload);
    source
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|id| plain(id, MAX_KEY))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_canonical_workspace_key_title_and_specification() {
        let long = "x".repeat(MAX_SPECIFICATION + 1);
        let cases: Vec<(&str, &str, &str, &str, bool)> = vec![
            ("/work/project", "key", "title", "spec", true),
            ("/", "key", "title", "", true),
            ("relative", "key", "title", "spec", false),
            ("/work/project/", "key", "title", "spec", false),
            ("/work//project", "key", "title", "spec", false),
            ("/work/./project", "key", "title", "spec", false),
            ("/work/../project", "key", "title", "spec", false),
            ("/work/project", "", "title", "spec", false),
            ("/work/project", "   ", "title", "spec", false),
            ("/work/project", "key\n", "title", "spec", false),
            ("/work/project", "key", "", "spec", false),
            ("/work/project", "key", "bad\u{7f}title", "spec", false),
            ("/work/project", "key", "title", long.as_str(), false),
        ];
        for (workspace, key, title, spec, valid) in cases {
            let actual = validate_request(workspace, key, title, spec).is_ok();
            assert_eq!(actual, valid, "{workspace:?} {key:?} {title:?}");
        }
    }

    #[test]
    fn session_args_carry_project_and_never_a_prompt() {
        let model =
            json!({"providerId": "prov", "modelId": "m", "options": {"reasoningLevel": "high"}});
        let servers = vec![json!({"name": "gptadmin"})];
        let base = SessionRequest {
            workspace: "/w",
            project_root: "/w/",
            request_key: "req-1",
            title: "owned",
            project_id: "project-1",
            mcp_servers: &[],
            model: None,
        };
        let plain_args = session_args(&base);
        assert_eq!(plain_args["projectId"], "project-1");
        assert_eq!(plain_args["workspacePath"], "/w/");
        assert_eq!(plain_args["workspaceIdentity"], "/w");
        assert_eq!(plain_args["workspaceKey"], "/w");
        assert_eq!(plain_args["persistence"], "deferred");
        assert_eq!(plain_args["mode"], "build");
        assert_eq!(plain_args["sessionTraceId"], "req-1");
        assert!(plain_args.get("prompt").is_none());
        assert!(plain_args.get("specification").is_none());
        assert!(plain_args.get("mcpServers").is_none());
        assert!(plain_args.get("model").is_none());
        assert!(plain_args.get("toolAllowlist").is_none());

        let full = session_args(&SessionRequest {
            title: "health_check",
            mcp_servers: &servers,
            model: Some(&model),
            ..base
        });
        assert_eq!(full["mcpServers"], json!([{"name": "gptadmin"}]));
        assert_eq!(full["model"], model);
        assert_eq!(full["thoughtLevel"], "high");
        assert_eq!(
            full["toolAllowlist"],
            json!(["Bash", "Read", "Edit", "Write", "Glob", "Grep"])
        );
    }

    #[test]
    fn session_id_prefers_nested_session_and_rejects_invalid_ids() {
        let cases: Vec<(Value, Option<&str>)> = vec![
            (json!({"session": {"sessionId": "nested"}}), Some("nested")),
            (json!({"sessionId": "root"}), Some("root")),
            (json!({"session": {}, "sessionId": "root"}), Some("root")),
            (
                json!({"session": {"sessionId": "nested"}, "sessionId": "root"}),
                Some("nested"),
            ),
            (json!({"session": {"sessionId": "  "}}), None),
            (json!({"session": {"sessionId": "bad\nid"}}), None),
            (json!({"session": {"sessionId": 7}}), None),
            (json!({}), None),
        ];
        for (payload, expected) in cases {
            assert_eq!(session_id(&payload), expected, "{payload}");
        }
    }

    #[test]
    fn rename_args_target_the_confirmed_session_only() {
        assert_eq!(
            rename_args("/w", "native-1", "owned"),
            json!({"workspacePath": "/w", "workspaceIdentity": "/w", "workspaceKey": "/w", "taskId": "native-1", "title": "owned"})
        );
    }
}
