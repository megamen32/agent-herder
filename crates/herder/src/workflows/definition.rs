use super::*;
pub(super) mod file_format;
mod repository;
#[cfg(test)]
#[path = "definition_tests.rs"]
mod tests;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowDefinition {
    pub name: String,
    pub source: String,
    pub triggers: Option<Vec<crate::mcp::catalog::WorkflowTrigger>>,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub updated_at_ms: u64,
    /// True only for the definitions compiled into the binary.
    #[serde(default)]
    pub builtin: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowRevision {
    pub name: String,
    pub source: String,
    pub triggers: Option<Vec<crate::mcp::catalog::WorkflowTrigger>>,
    pub revision: u64,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkflowAutomation {
    pub automation_ref: String,
    pub workflow: String,
    pub trigger: crate::mcp::catalog::WorkflowTrigger,
    pub enabled: bool,
    pub revision: u64,
    pub created_at_ms: u64,
    pub updated_at_ms: u64,
    #[serde(default)]
    pub next_fire_at_ms: Option<u64>,
    #[serde(default)]
    pub last_fired_at_ms: Option<u64>,
    #[serde(default)]
    pub last_run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diagnostic: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlockDefinition {
    pub name: String,
    pub source: String,
    pub signature: String,
}

pub(super) fn validate_definition(definition: &WorkflowDefinition) -> io::Result<()> {
    if definition.name.is_empty() || definition.name.len() > 128 || definition.source.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid workflow definition",
        ));
    }
    validate_source(&definition.source)
}

