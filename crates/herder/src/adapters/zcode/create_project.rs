//! Pure ZCode native project resolution for `createSession`.
//!
//! Mirrors `resolveNativeProjectId` in `src/adapters/zcode.ts`: exactly one
//! registered native project must own the workspace as its only root, and all
//! registered projects must share one owner host namespace.

use crate::adapters::zcode::directory::bare;
use serde_json::Value;

const HOST_NAMESPACE: &str =
    "ZCode native project mapping has a missing or mixed owner host namespace";
const NO_PROJECTS: &str =
    "ZCode native project mapping has no registered projects for its owner namespace";
const NOT_EXACTLY_ONE: &str =
    "ZCode native project mapping requires one registered project with the exact workspace root";
const ID_MISSING: &str = "ZCode native project mapping has no project id";

fn text(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
}

/// The registered native project of one directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeProject {
    pub id: String,
    /// The root as registered, possibly with a trailing slash: ZCode compares it literally.
    pub root: String,
}

fn single_root(project: &Value) -> Option<&str> {
    match project.get("roots").and_then(Value::as_array)?.as_slice() {
        [root] => text(root.get("rootPath")),
        _ => None,
    }
}

/// The reason a directory cannot be created in: it must be opened as a project in ZCode first.
pub fn not_open_as_project(cwd: &str, detail: &str) -> String {
    format!(
        "каталог {cwd} не открыт как проект ZCode ({detail}): откройте его как проект в ZCode и повторите."
    )
}

/// The native project that owns exactly `workspace` as its single root. Trailing slashes of the
/// registered root do not matter for the match.
pub fn resolve_project(tree: &Value, workspace: &str) -> Result<NativeProject, &'static str> {
    let projects = tree
        .get("projects")
        .and_then(Value::as_array)
        .filter(|projects| !projects.is_empty())
        .ok_or(NO_PROJECTS)?;
    let host_ids: Vec<Option<&str>> = projects
        .iter()
        .map(|project| text(project.get("hostId")))
        .collect();
    let native_host = host_ids.first().copied().flatten().ok_or(HOST_NAMESPACE)?;
    if host_ids.iter().any(|host| *host != Some(native_host)) {
        return Err(HOST_NAMESPACE);
    }
    let matches: Vec<(&Value, &str)> = projects
        .iter()
        .filter_map(|project| single_root(project).map(|root| (project, root)))
        .filter(|(_, root)| bare(root) == workspace)
        .collect();
    let [(project, root)] = matches.as_slice() else {
        return Err(NOT_EXACTLY_ONE);
    };
    text(project.get("id"))
        .map(|id| NativeProject {
            id: id.to_owned(),
            root: (*root).to_owned(),
        })
        .ok_or(ID_MISSING)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn project(id: &str, host: &str, roots: Value) -> Value {
        json!({"id": id, "hostId": host, "roots": roots})
    }

    fn root(path: &str) -> Value {
        json!([{"rootPath": path}])
    }

    #[test]
    fn resolves_only_the_exact_single_root_in_one_host_namespace() {
        let cases: Vec<(&str, Value, &str, Result<&str, &str>)> = vec![
            (
                "exact single root",
                json!({"projects": [project("p1", "h1", root("/w"))]}),
                "/w",
                Ok("p1"),
            ),
            (
                "trailing slash on the registered root",
                json!({"projects": [project("p1", "h1", root("/w/"))]}),
                "/w",
                Ok("p1"),
            ),
            (
                "filesystem root stays comparable",
                json!({"projects": [project("p1", "h1", root("/"))]}),
                "/",
                Ok("p1"),
            ),
            (
                "other projects in the same namespace do not block a match",
                json!({"projects": [project("p1", "h1", root("/w")), project("p2", "h1", root("/x"))]}),
                "/w",
                Ok("p1"),
            ),
            (
                "two projects own the same root",
                json!({"projects": [project("p1", "h1", root("/w")), project("p2", "h1", root("/w"))]}),
                "/w",
                Err(NOT_EXACTLY_ONE),
            ),
            (
                "no registered projects",
                json!({"projects": []}),
                "/w",
                Err(NO_PROJECTS),
            ),
            ("missing tree", json!({}), "/w", Err(NO_PROJECTS)),
            (
                "root mismatch",
                json!({"projects": [project("p1", "h1", root("/other"))]}),
                "/w",
                Err(NOT_EXACTLY_ONE),
            ),
            (
                "a sub-path is not the exact root",
                json!({"projects": [project("p1", "h1", root("/w/sub"))]}),
                "/w",
                Err(NOT_EXACTLY_ONE),
            ),
            (
                "a project with two roots never matches",
                json!({"projects": [project("p1", "h1", json!([{"rootPath": "/w"}, {"rootPath": "/x"}]))]}),
                "/w",
                Err(NOT_EXACTLY_ONE),
            ),
            (
                "a missing host on the first project",
                json!({"projects": [json!({"id": "p1", "roots": root("/w")}), project("p2", "h1", root("/x"))]}),
                "/w",
                Err(HOST_NAMESPACE),
            ),
            (
                "mixed host namespaces",
                json!({"projects": [project("p1", "h1", root("/w")), project("p2", "h2", root("/x"))]}),
                "/w",
                Err(HOST_NAMESPACE),
            ),
            (
                "matching project without an id",
                json!({"projects": [json!({"hostId": "h1", "roots": root("/w")})]}),
                "/w",
                Err(ID_MISSING),
            ),
        ];
        for (name, tree, workspace, expected) in cases {
            let actual = resolve_project(&tree, workspace);
            assert_eq!(actual.as_ref().map(|p| p.id.as_str()).map_err(|e| *e), expected, "{name}");
        }
        let tree = json!({"projects": [project("p1", "h1", root("/w/"))]});
        assert_eq!(resolve_project(&tree, "/w").unwrap().root, "/w/", "the registered spelling is kept");
    }
}
