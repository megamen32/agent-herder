use super::*;
use herder::mcp::catalog_watch;
use rmcp::{model::SubscriptionFilter, service::SubscriptionContext};

impl ServerHandler for MultiOwner {
    herder::hand_out_guide!();
    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.primary().server.get_tool(name)
    }
    fn get_info(&self) -> ServerConfig {
        self.primary().server.get_info()
    }
    fn accepted_subscription_filter(&self, _: &SubscriptionFilter) -> Option<SubscriptionFilter> {
        catalog_watch::accepted()
    }
    async fn listen(&self, subscription: SubscriptionContext) -> Result<(), ErrorData> {
        catalog_watch::listen(subscription).await
    }
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        self.primary().server.supported_protocol_versions()
    }
    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.primary().server.list_tools(request, ctx).await
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let request = if request.name.starts_with("resume_after") {
            match self.wait_alias(request, &ctx).await {
                Some(request) => request,
                None => return Ok(denied("invalid_legacy_wait")),
            }
        } else {
            request
        };
        let route_name = herder::mcp::catalog::routed_tool(request.name.as_ref());
        let route_action = request.arguments.as_ref().and_then(|args| {
            herder::mcp::catalog::routed_action(request.name.as_ref(), &Value::Object(args.clone()))
        });
        if route_name == "sessions"
            && let Some(mut args) = request.arguments.clone()
            && route_action.as_deref() == Some("list")
            && (args.contains_key("limit")
                || args.contains_key("status")
                || args.get("parent").is_some_and(Value::is_string))
        {
            // A parent asking for its children, on any route, also hears what each one is doing now.
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64);
            let shape = ListShape {
                limit: args
                    .remove("limit")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as usize),
                status: args
                    .remove("status")
                    .and_then(|v| v.as_str().map(str::to_owned)),
                children_now: args
                    .get("parent")
                    .is_some_and(Value::is_string)
                    .then_some(now),
            };
            let mut inner = request;
            inner.arguments = Some(args);
            let response = self.route_call(inner, ctx).await?;
            return Ok(shape.apply(response));
        }
        self.route_call(request, ctx).await
    }
    async fn get_task(
        &self,
        request: GetTaskParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        if self.bindings.len() == 1 {
            return self.bindings[0].server.get_task(request, ctx).await;
        }
        let mut owner = None;
        for binding in self.bindings.iter() {
            if binding
                .server
                .has_task(&request.task_id)
                .map_err(|_| unavailable())?
            {
                if owner.is_some() {
                    return Err(unavailable());
                }
                owner = Some(binding);
            }
        }
        owner
            .ok_or_else(unavailable)?
            .server
            .get_task(request, ctx)
            .await
    }
}

/// Stdio lives across adapter restarts; each request sees one roster snapshot.
pub(super) struct CurrentOwners(pub(super) super::serve::LiveOwners);

impl ServerHandler for CurrentOwners {
    herder::hand_out_guide!();

    fn get_tool(&self, name: &str) -> Option<rmcp::model::Tool> {
        self.0.server_handler().get_tool(name)
    }

    fn get_info(&self) -> ServerConfig {
        self.0.server_handler().get_info()
    }

    fn accepted_subscription_filter(&self, filter: &SubscriptionFilter) -> Option<SubscriptionFilter> {
        self.0.server_handler().accepted_subscription_filter(filter)
    }

    async fn listen(&self, subscription: SubscriptionContext) -> Result<(), ErrorData> {
        self.0.server_handler().listen(subscription).await
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        self.0.server_handler().supported_protocol_versions()
    }

    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        self.0.server_handler().list_tools(request, ctx).await
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        self.0.server_handler().call_tool(request, ctx).await
    }

    async fn get_task(
        &self,
        request: GetTaskParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        self.0.server_handler().get_task(request, ctx).await
    }
}
