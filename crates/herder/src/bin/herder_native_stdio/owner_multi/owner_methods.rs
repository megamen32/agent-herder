use super::*;

impl MultiOwner {
    /// The canonical session_ref of a native session id, when exactly one
    /// harness on one node has it registered.
    pub(super) async fn resolve_native(
        &self,
        native_session_id: &str,
        ctx: &RequestContext<RoleServer>,
    ) -> Option<String> {
        let mut seen = HashSet::new();
        let mut found = HashSet::new();
        for binding in self.bindings.iter() {
            let node = canonical_host_id(&binding.instance.node.0).to_owned();
            if !seen.insert((binding.harness.clone(), node.clone())) {
                continue;
            }
            let mut arguments = serde_json::Map::new();
            arguments.insert("harness".into(), json!(binding.harness));
            arguments.insert("native_session_id".into(), json!(native_session_id));
            arguments.insert("node_ref".into(), json!(node));
            let resolve = CallToolRequestParams::new("session_resolve").with_arguments(arguments);
            if let Ok(CallToolResponse::Complete(result)) =
                self.primary().server.call_tool(resolve, ctx.clone()).await
                && result.is_error != Some(true)
                && let Some(session_ref) = result
                    .structured_content
                    .as_ref()
                    .and_then(|value| value["session_ref"].as_str())
            {
                found.insert(session_ref.to_owned());
            }
        }
        (found.len() == 1)
            .then(|| found.into_iter().next())
            .flatten()
    }

    pub(super) fn primary(&self) -> &BoundOwner {
        self.bindings
            .iter()
            .find(|binding| binding.adapter_available)
            .unwrap_or(&self.bindings[0])
    }
    pub(super) fn by_instance(&self, instance: &str) -> Result<&BoundOwner, ErrorData> {
        self.bindings
            .iter()
            .find(|binding| binding.instance.instance_id == instance)
            .map(AsRef::as_ref)
            .ok_or_else(unavailable)
    }
    pub(super) fn by_session(&self, session: &str) -> Result<&BoundOwner, ErrorData> {
        let mut found = None;
        for binding in self.bindings.iter() {
            let policy = &binding.policy;
            if policy
                .session_read_grant(
                    &policy.principal,
                    &binding.instance,
                    &SessionRef(session.into()),
                )
                .map_err(|_| unavailable())?
                .is_some()
            {
                if found.is_some() {
                    return Err(unavailable());
                }
                found = Some(binding);
            }
        }
        found.map(AsRef::as_ref).ok_or_else(unavailable)
    }

    pub(super) async fn route_native_reference(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(supplied) = request
            .arguments
            .as_ref()
            .and_then(|args| args.get("session_ref"))
            .and_then(Value::as_str)
        else {
            return Ok(denied("session_unavailable"));
        };
        let mut selected = None;
        for binding in self.bindings.iter() {
            if super::super::owner_reads::authorize_reference(
                &binding.identity,
                &binding.policy,
                &binding.instance,
                supplied,
            )
            .is_ok()
            {
                if selected.is_some() {
                    return Ok(denied("ambiguous_native_identity"));
                }
                selected = Some(binding);
            }
        }
        let Some(binding) = selected else {
            return Ok(denied("session_unavailable"));
        };
        if !binding.adapter_available {
            return Ok(native_reference_unavailable(
                true,
                binding.startup_reason.as_deref(),
            ));
        }
        binding.server.call_tool(request, ctx).await
    }
}
