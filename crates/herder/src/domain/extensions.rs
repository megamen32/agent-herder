//! What an adapter can attach to its harness: MCP servers and skills.
//!
//! The adapter declares the `extensions` block in its AHAP capabilities. An
//! absent block means "not supported", never an error.
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionKind {
    Mcp,
    Skill,
}

impl ExtensionKind {
    pub const ALL: [Self; 2] = [Self::Mcp, Self::Skill];

    pub fn key(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Skill => "skill",
        }
    }
}

/// Where the harness keeps the entry. `runtime` lives only until the harness reloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExtensionScope {
    Global,
    Project,
    Runtime,
    Builtin,
}

/// One declared kind, reduced to what callers may rely on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KindSupport {
    pub scopes: Vec<String>,
    pub actions: Vec<String>,
    pub enable_by_display_name: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtensionCaps {
    mcp: Option<KindSupport>,
    skill: Option<KindSupport>,
}

impl ExtensionCaps {
    /// Reads `capabilities.extensions`; malformed parts count as undeclared.
    pub fn declared(capabilities: &Value) -> Self {
        let kind = |kind: ExtensionKind| {
            let block = capabilities["extensions"][kind.key()].as_object()?;
            let words = |key: &str| -> Vec<String> {
                block
                    .get(key)
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|word| word.as_str().map(str::to_owned))
                    .collect()
            };
            Some(KindSupport {
                scopes: words("scopes"),
                actions: words("actions"),
                enable_by_display_name: block.get("enableByDisplayName").and_then(Value::as_bool) == Some(true),
            })
        };
        Self {
            mcp: kind(ExtensionKind::Mcp),
            skill: kind(ExtensionKind::Skill),
        }
    }

    pub fn kind(&self, kind: ExtensionKind) -> Option<&KindSupport> {
        match kind {
            ExtensionKind::Mcp => self.mcp.as_ref(),
            ExtensionKind::Skill => self.skill.as_ref(),
        }
    }
}

/// Which kinds the adapter is asked for, and why the others are not.
#[derive(Debug, PartialEq)]
pub struct ListPlan {
    pub read: Vec<ExtensionKind>,
    pub support: Value,
}

pub fn plan_list(caps: &ExtensionCaps, kind: Option<ExtensionKind>, project: bool) -> ListPlan {
    let mut plan = ListPlan {
        read: Vec::new(),
        support: json!({}),
    };
    for asked in ExtensionKind::ALL {
        if kind.is_some_and(|only| only != asked) {
            continue;
        }
        let declared = caps.kind(asked);
        let reason = match declared {
            Some(s) if !s.actions.iter().any(|a| a == "list") => Some("list_unsupported"),
            Some(s) if project && !s.scopes.iter().any(|v| v == "project") => {
                Some("scope_unsupported")
            }
            Some(_) => None,
            None => Some("not_declared"),
        };
        let mut row = json!({"supported":reason.is_none()});
        if let Some(declared) = declared {
            row["scopes"] = json!(declared.scopes);
            row["actions"] = json!(declared.actions);
        }
        match reason {
            Some(reason) => row["reason"] = json!(reason),
            None => plan.read.push(asked),
        }
        plan.support[asked.key()] = row;
    }
    plan
}

/// A project is an absolute directory on the harness host, without `..` steps.
pub fn valid_project(project: &str) -> bool {
    project.starts_with('/')
        && project.len() <= 4096
        && !project.chars().any(char::is_control)
        && !project.split('/').any(|step| step == "..")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn caps() -> ExtensionCaps {
        ExtensionCaps::declared(&json!({"extensions":{
            "mcp":{"scopes":["global","project"],"actions":["list"]},
            "skill":{"scopes":["global"],"actions":["list"]}}}))
    }

    #[test]
    fn an_absent_or_malformed_block_is_undeclared() {
        for block in [
            json!({}),
            json!({"extensions":null}),
            json!({"extensions":[]}),
            json!({"extensions":{"mcp":true}}),
        ] {
            assert_eq!(ExtensionCaps::declared(&block), ExtensionCaps::default());
        }
        let plan = plan_list(&ExtensionCaps::default(), None, false);
        assert!(plan.read.is_empty());
        for kind in ["mcp", "skill"] {
            assert_eq!(
                plan.support[kind],
                json!({"supported":false,"reason":"not_declared"})
            );
        }
    }

    #[test]
    fn only_declared_kinds_and_scopes_are_read() {
        use ExtensionKind::*;
        for (kind, project, read, reason) in [
            (None, false, vec![Mcp, Skill], None),
            (None, true, vec![Mcp], Some("scope_unsupported")),
            (Some(Skill), true, vec![], Some("scope_unsupported")),
            (Some(Skill), false, vec![Skill], None),
        ] {
            let plan = plan_list(&caps(), kind, project);
            assert_eq!(plan.read, read, "{kind:?} {project}");
            assert_eq!(plan.support["skill"]["reason"].as_str(), reason);
        }
        assert!(plan_list(&caps(), Some(Mcp), false).support["skill"].is_null());
        let write_only =
            ExtensionCaps::declared(&json!({"extensions":{"mcp":{"scopes":["global"],"actions":["add"]}}}));
        let plan = plan_list(&write_only, Some(Mcp), false);
        assert_eq!(plan.support["mcp"]["reason"], "list_unsupported");
    }

    #[test]
    fn a_project_is_an_absolute_directory() {
        assert!(valid_project("/home/u/project"));
        for bad in ["", "project", "~/project", "/a/../b", "/a\nb"] {
            assert!(!valid_project(bad), "{bad:?}");
        }
    }
}
