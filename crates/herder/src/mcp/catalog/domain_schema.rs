
// Schema mirrors for domain types owned outside the MCP module. Serde remains
// the dispatch authority; conformance tests cover the mirrored representations.
    use schemars::JsonSchema;
    #[derive(JsonSchema)]
    #[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
    pub enum Scope {
        Global,
        Project { project_ref: String },
        Node { node_ref: String },
    }
    #[derive(JsonSchema)]
    #[serde(
        tag = "type",
        content = "name",
        rename_all = "snake_case",
        deny_unknown_fields
    )]
    pub enum Kind {
        Workspace,
        Deployment,
        Device,
        Plan,
        Other(String),
    }
    #[derive(JsonSchema)]
    #[serde(rename_all = "snake_case")]
    pub enum Availability {
        Available,
        Unavailable,
        Unknown,
    }
    #[derive(JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Attachment {
        node_ref: String,
        route_ref: Option<String>,
        availability: Availability,
        observed_at: String,
    }
