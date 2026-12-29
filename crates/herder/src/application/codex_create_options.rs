//! Portable Codex create request fields, not authority to execute a request.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct CodexCreateOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub service_tier: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unchanged_create_option_serialization_for_durable_bindings() {
        let options=CodexCreateOptions::default();
        assert_eq!(serde_json::to_string(&options).unwrap(),
            r#"{"cwd":null,"reasoning_effort":null,"service_tier":null}"#);
        let options=CodexCreateOptions {parent:Some("parent".into()),
            name:Some("name".into()), cwd:Some("/work".into()), model:Some("model".into()),
            reasoning_effort:Some("high".into()),service_tier:Some("fast".into())};
        assert_eq!(serde_json::to_string(&options).unwrap(),
            r#"{"parent":"parent","name":"name","cwd":"/work","model":"model","reasoning_effort":"high","service_tier":"fast"}"#);
    }
}
