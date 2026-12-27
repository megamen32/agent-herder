// Discovery and input dispatch both come from this declaration. Dispatch only
// parses and classifies requests; it never executes an operation.
macro_rules! catalog {
    ($( $name:literal => $variant:ident($ty:ty) { read: [$($read:literal),* $(,)?], mutate: [$($write:literal),* $(,)?] } ),* $(,)?) => {
        #[derive(Debug, Clone, PartialEq)]
        pub enum Request { $($variant($ty)),*, Coordination { name: &'static str, arguments: serde_json::Value } }
        impl Request {
            /// Fixed catalog group for internal diagnostics, never payload fields.
            pub(crate) fn diagnostic_group(&self) -> &'static str {
                match self {
                    $(Self::$variant(_) => $name,)*
                    Self::Coordination { .. } => "coordination",
                }
            }
        }
        pub fn legacy_schema(name: &str) -> Option<serde_json::Value> {
            Some(match name {
                $($name => {
                    let schema = serde_json::to_value(schemars::schema_for!($ty)).expect("schema serializes");
                    if $name == "deliver" { delivery_schema(schema) } else if $name == "export" { export_schema(schema) } else { schema }
                }),*
                "agent_herder_search" => serde_json::to_value(schemars::schema_for!(IndexedSearch)).expect("schema serializes"),
                _ => return None,
            })
        }
        pub fn action_access(tool: &str, action: &str) -> Option<Access> {
            match tool {
                $($name => match action {
                    $( $read => Some(Access::Read), )*
                    $( $write => Some(Access::Mutate), )*
                    _ => None,
                }),*
                _ => None,
            }
        }
        pub const CATALOG_ACTIONS: &[(&str, &str, Access)] = &[
            $(
                $(($name, $read, Access::Read),)*
                $(($name, $write, Access::Mutate),)*
            )*
        ];
        pub fn discovery() -> Vec<ToolDefinition> {
            definitions(ADVERTISED)
        }
        pub(super) fn definitions(rows: &[Flat]) -> Vec<ToolDefinition> {
            rows.iter().map(|row| {
                let mut schema = flat_schema(row);
                crate::mcp::lax_int::widen_integers(&mut schema);
                ToolDefinition { name: row.name, description: row.description, read_only_hint: row.read_only, input_schema: object_input_schema(schema) }
            }).collect()
        }
        pub fn dispatch(mut name: &str, input: serde_json::Value) -> Result<Dispatched, DispatchError> {
            let mut input = input;
            if name == "search_transcripts"
                && let Some(fields) = input.as_object_mut()
            {
                fields.retain(|key, value| !(value.is_null() && matches!(key.as_str(), "session_ref" | "around")));
            }
            name = narrowed(name, &input);
            let flat_request = flat(name).is_some();
            if let Some(row) = flat(name) {
                let fields = input.as_object_mut().ok_or(DispatchError::UnclassifiedAction)?;
                if fields.contains_key("action") {
                    return Err(DispatchError::InvalidArguments(format!("tool {} does not accept action", row.name)));
                }
                if let Some(action) = row.action {
                    fields.insert("action".into(), serde_json::Value::String(action.into()));
                }
                name = row.tool;
            }
            if name == "deliver"
                && input.get("action").is_none()
                && ["target", "sender", "inputId", "message"].iter().any(|key| input.get(*key).is_some())
            {
                let envelope = serde_json::from_value::<DeliveryEnvelope>(input)
                    .map_err(DispatchError::InvalidInput)?;
                return Ok(Dispatched {
                    request: Request::Deliver(Deliver::Envelope {
                        settings: envelope.settings,
                        target: envelope.target,
                        sender: envelope.sender,
                        input_id: envelope.input_id,
                        message: envelope.message,
                        attachments: envelope.attachments,
                    }),
                    access: Access::Mutate,
                });
            }
            if let Some(&name) = COORDINATION_TOOLS.iter().find(|&&tool| tool == name) {
                if !input.is_object() {
                    return Err(DispatchError::UnclassifiedAction);
                }
                let access = if coordination_is_read(name, &input) { Access::Read } else { Access::Mutate };
                return Ok(Dispatched { request: Request::Coordination { name, arguments: input }, access });
            }
            if !flat_request && (name == "agent_herder_search" || (name == "search" && input.get("scope").and_then(|s| s.as_str()) == Some("indexed"))) {
                let fields = input.as_object_mut().ok_or(DispatchError::UnclassifiedAction)?;
                fields.remove("scope");
                let filters = serde_json::from_value(input).map_err(DispatchError::InvalidInput)?;
                return Ok(Dispatched { request: Request::Search(Search::Indexed(filters)), access: Access::Read });
            }
            let name = match name {
                "session_queue" => {
                    if input.get("action").is_none() || !input.is_object() { return Err(DispatchError::UnclassifiedAction); }
                    input["action"] = serde_json::json!(if input["action"] == "get" {"queue_get"} else if input["action"] == "resume" {"queue_resume"} else {return Err(DispatchError::UnclassifiedAction)});
                    "session"
                }
                "session_queue_processing_get" | "session_queue_processing_resume" => {
                    if input.get("action").is_some() || !input.is_object() { return Err(DispatchError::UnclassifiedAction); }
                    input["action"] = serde_json::json!(if name.ends_with("_get") {"queue_get"} else {"queue_resume"});
                    "session"
                }
                other => other,
            };
            if name == "export" && input.get("action").is_none() && (input.get("sessionId").is_some() || input.get("session_ref").is_some()) { input["action"] = serde_json::json!("export"); }
            if !flat_request && name == "search" && input["action"] == "search" && input.get("mode").is_some() {
                input["action"] = serde_json::json!("indexed");
                if let Some(project) = input.as_object_mut().unwrap().remove("project_ref") { input["project"] = project; }
            }
            let action = match name {
                "job_list" => Some("list"),
                "job_get" => Some("get"),
                "job_cancel" => Some("cancel"),
                _ => input.get("action").and_then(|v| v.as_str()),
            }.map(str::to_owned);
            match name {
                $($name => {
                    // LLM clients spell integers as strings; rewrite exactly the
                    // properties this tool's advertised schema declares as integers.
                    let mut schema = serde_json::to_value(schemars::schema_for!($ty)).expect("schema serializes");
                    schema = if $name == "deliver" { delivery_schema(schema) } else if $name == "export" { export_schema(schema) } else { schema };
                    crate::mcp::lax_int::widen_integers(&mut schema);
                    let mut input = input;
                    crate::mcp::lax_int::coerce_integer_strings(&schema, &mut input);
                    let request = serde_json::from_value::<$ty>(input)
                        .map(Request::$variant).map_err(DispatchError::InvalidInput)?;
                    let access = match action.as_deref() {
                        $(Some($read) => Access::Read,)*
                        $(Some($write) => Access::Mutate,)*
                        _ => return Err(DispatchError::UnclassifiedAction),
                    };
                    Ok(Dispatched { request, access })
                }),*,
                _ => Err(DispatchError::UnknownTool),
            }
        }
    };
}
macro_rules! schema_as {
    ($actual:ty => $mirror:ty) => {
        impl schemars::JsonSchema for $actual {
            fn schema_name() -> std::borrow::Cow<'static, str> {
                <$mirror as schemars::JsonSchema>::schema_name()
            }
            fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
                <$mirror as schemars::JsonSchema>::json_schema(generator)
            }
        }
    };
}
macro_rules! actions {
    ($name:ident { $($(#[$variant_meta:meta])* $variant:ident $( { $($(#[$field_meta:meta])* $field:ident : $ty:ty),* $(,)? } )?),* $(,)? }) => {
        #[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
        #[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
        pub enum $name { $($(#[$variant_meta])* $variant $( { $($(#[$field_meta])* $field: $ty),* } )?),* }
    };
}
