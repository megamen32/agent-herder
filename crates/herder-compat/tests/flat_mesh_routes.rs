use std::borrow::Cow;

use herder_compat::{LegacyEdge, export_mesh::Mesh};
use rmcp::{
    ClientServiceExt, ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ClientCapabilities, ClientConfig,
        Implementation, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
        ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
};
use serde_json::json;

#[derive(Clone, Copy)]
struct Native;

impl ServerHandler for Native {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_protocol_version(ProtocolVersion::V_2026_07_28)
            .with_server_info(Implementation::new("flat-mesh-fixture", "1"))
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28])
    }

    async fn list_tools(
        &self,
        _: Option<PaginatedRequestParams>,
        _: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(vec![Tool::new(
            "session_export",
            "export a session",
            json!({"type":"object"}).as_object().unwrap().clone(),
        )]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.unwrap_or_default();
        let value = match request.name.as_ref() {
            "discover_instances" => {
                return Ok(CallToolResult::structured_error(json!({"code":"unknown_tool"})).into());
            }
            "discover" if args["action"] == "instances" => json!({
                "instances":[{"node_ref":"local","harness":"codex"}]
            }),
            "session_resolve" => return Err(ErrorData::invalid_params("invalid tool name", None)),
            "session" if args["action"] == "resolve" => json!({
                "owner":{"node_ref":"local","harness":"codex","native_session_id":"native-session"},
                "session_ref":"session:local"
            }),
            "session_export" => json!({
                "route": if args.contains_key("hostId") { "mesh" } else { "direct" }
            }),
            "watch_list" => json!({"pins": []}),
            "discover_model_quotas" => json!({}),
            _ => return Err(ErrorData::invalid_params("unexpected fixture tool", None)),
        };
        Ok(CallToolResult::structured(value).into())
    }
}

#[tokio::test]
async fn flat_session_export_uses_the_configured_export_mesh() {
    let (native_client_io, native_server_io) = tokio::io::duplex(16 * 1024);
    let native_server = tokio::spawn(async move {
        let service = Native.serve(native_server_io).await.unwrap();
        let _ = service.waiting().await;
    });
    let native_client = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("flat-mesh-client", "1"),
    )
    .with_protocol_version(ProtocolVersion::V_2026_07_28)
    .serve_with_lifecycle(
        native_client_io,
        rmcp::service::ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    )
    .await
    .unwrap();

    let edge = LegacyEdge::new(native_client.peer().clone())
        .with_export_mesh(Mesh::from_json("{}").unwrap());
    let (legacy_client_io, legacy_server_io) = tokio::io::duplex(16 * 1024);
    let legacy_server = tokio::spawn(async move {
        let service = edge.serve(legacy_server_io).await.unwrap();
        let _ = service.waiting().await;
    });
    let legacy_client = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("flat-mesh-test", "1"),
    )
    .with_protocol_version(ProtocolVersion::V_2025_06_18)
    .serve(legacy_client_io)
    .await
    .unwrap();

    let response = legacy_client
        .peer()
        .call_tool_once(
            CallToolRequestParams::new("session_export").with_arguments(
                json!({"session_ref":"native-session"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    let CallToolResponse::Complete(result) = response else {
        panic!("expected a complete response")
    };
    assert_eq!(result.structured_content.unwrap()["route"], "mesh");

    let response = legacy_client
        .peer()
        .call_tool_once(
            CallToolRequestParams::new("watch_status")
                .with_arguments(json!({}).as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    let CallToolResponse::Complete(result) = response else {
        panic!("expected a complete watch response")
    };
    assert_eq!(
        result.structured_content.unwrap()["summary"],
        "0 pinned; 0 need attention. "
    );

    let response = legacy_client
        .peer()
        .call_tool_once(CallToolRequestParams::new("watch_status"))
        .await
        .unwrap();
    let CallToolResponse::Complete(result) = response else {
        panic!("expected a complete watch response without arguments")
    };
    assert_eq!(
        result.structured_content.unwrap()["summary"],
        "0 pinned; 0 need attention. "
    );

    legacy_client.cancel().await.unwrap();
    native_client.cancel().await.unwrap();
    legacy_server.abort();
    native_server.abort();
}
