//! Experimental request-authenticated HTTP transport. No authority or listener is
//! configured here; the embedding owner must supply both over trusted channels.
pub mod transcription;
#[cfg(unix)]
pub mod authority_channel;
pub mod fleet_api;
pub mod history;
#[cfg(unix)]
pub mod lease_hold;
pub mod mailbox;
#[cfg(unix)]
pub mod telegram_mirror;
pub mod dot_questions;
#[cfg(unix)]
pub mod mailbox_first;
#[cfg(unix)]
pub mod next_steps;
pub mod mailbox_limit;
#[cfg(unix)]
pub mod mailbox_said;
pub mod primary;

/// Collect the trusted owner profiles passed to the HTTP runtime.
pub fn profile_paths(args: &[&str]) -> Result<Vec<std::path::PathBuf>, &'static str> {
    let mut profiles = Vec::new();
    let mut index = 1;
    while index < args.len() {
        match args[index] {
            "--trusted-owner-profile" => {
                let path = args.get(index + 1).ok_or("missing profile path")?;
                profiles.push((*path).into());
                index += 2;
            }
            "--listen"
            | "--auth-config"
            | "--web-root"
            | "--public-origin"
            | "--owner-profile-list"
            | "--issue-oauth-token" => {
                index += 2;
            }
            "--insecure-no-auth" => index += 1,
            _ => return Err("unknown option"),
        }
    }
    if profiles.is_empty() {
        return Err("--trusted-owner-profile required");
    }
    Ok(profiles)
}
use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use herder::{
    auth::identity::{ConnectionIdentity, OAuthAuthority, OAuthPolicy, authenticate_oauth_request},
    mcp::{catalog, transport::{ApplicationPort, window}},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde_json::{Value, json};
use std::{borrow::Cow, sync::Arc};

#[derive(Clone)]
struct VerifiedRequest(ConnectionIdentity);
#[derive(Clone)]
struct AuthState {
    authority: Arc<dyn OAuthAuthority>,
    policy: OAuthPolicy,
    challenge: HeaderValue,
}

fn bearer_challenge(policy: &OAuthPolicy) -> Option<HeaderValue> {
    // Resource discovery is relative to the configured audience, even when
    // a separate host issues tokens. Request and proxy headers have no role.
    let uri = policy.audience.parse::<Uri>().ok()?;
    let authority = uri.authority()?;
    if uri.scheme_str() != Some("https")
        || authority.host().is_empty()
        || authority.as_str().contains('@')
        || uri.query().is_some()
        || uri.path().contains(['"', '\\'])
        || policy.required_scope.is_empty()
        || !policy
            .required_scope
            .bytes()
            .all(|b| matches!(b, 0x21 | 0x23..=0x5b | 0x5d..=0x7e))
    {
        return None;
    }
    let path = if uri.path() == "/" { "" } else { uri.path() };
    let value = format!(
        r#"Bearer resource_metadata="https://{authority}/.well-known/oauth-protected-resource{path}", scope="{}""#,
        policy.required_scope,
    );
    HeaderValue::from_str(&value).ok()
}

impl AuthState {
    fn unauthorized(&self) -> Response {
        (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, self.challenge.clone())],
        )
            .into_response()
    }
}

async fn authorize(State(state): State<AuthState>, mut request: Request, next: Next) -> Response {
    if request
        .headers()
        .get_all(header::AUTHORIZATION)
        .iter()
        .count()
        != 1
    {
        return state.unauthorized();
    }
    let token = match request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
    {
        Some(v) if !v.is_empty() && !v.contains(char::is_whitespace) => v,
        _ => return state.unauthorized(),
    };
    let identity = match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        authenticate_oauth_request(state.authority.as_ref(), token, &state.policy),
    )
    .await
    {
        Ok(Ok(value)) => value,
        _ => return state.unauthorized(),
    };
    request.extensions_mut().insert(VerifiedRequest(identity));
    next.run(request).await
}

#[derive(Clone)]
struct HttpServer {
    app: Arc<dyn ApplicationPort>,
}
impl ServerHandler for HttpServer {
    herder::hand_out_guide!();
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(herder::compatibility::peer_capabilities(ServerCapabilities::builder().enable_tools()
            .enable_resources().enable_skills().enable_prompts().build()))
            .with_instructions(herder::mcp::transport::guide::INSTRUCTIONS)
            .with_server_info(Implementation::new("agent-herder", herder::VERSION))
    }
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28])
    }
    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        require_identity(&ctx)?;
        if request.and_then(|p| p.cursor).is_some() {
            return Err(ErrorData::invalid_params("unknown cursor", None));
        }
        let result = ListToolsResult {
            tools: herder::mcp::transport::tools(),
            ..Default::default()
        };
        Ok(result)
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let identity = require_identity(&ctx)?;
        if request.input_responses.is_some() || request.request_state.is_some() {
            return Err(ErrorData::invalid_params(
                "request continuation is unsupported",
                None,
            ));
        }
        let raw_input = Value::Object(request.arguments.clone().unwrap_or_default());
        let deprecated = catalog::legacy_deprecation(&request.name, &raw_input);
        if let Some(deprecated) = &deprecated {
            herder::qlog!(
                "deprecated herder MCP tool caller=oauth tool={} use={} removed_after={}",
                request.name,
                deprecated["use"].as_str().unwrap_or("unknown"),
                deprecated["removed_after"].as_str().unwrap_or("unknown")
            );
        }
        let parsed = catalog::dispatch(&request.name, raw_input).map_err(|error| {
            let message = dispatch_error_message(&request.name, &error);
            ErrorData::invalid_params(message, None)
        })?;
        if matches!(
            &parsed.request,
            catalog::Request::Session(catalog::Session::Context { session_ref: None })
        ) {
            // OAuth identifies the account, not the conversation that invoked
            // the tool. An explicit target is authorized by the application;
            // it must not become a transport-verified self binding.
            return Ok(CallToolResult::structured_error(
                json!({"code":"self_binding_required","effect":"none"}),
            )
            .into());
        }
        if matches!(&parsed.request, catalog::Request::Coordination { name, .. } if *name == window::TOOL) {
            return Ok(window::opened().into());
        }
        let discovery = matches!(&parsed.request, catalog::Request::Discover(catalog::Discover::Instances { .. }));
        if !discovery
            && let Some(message) =
                herder::compatibility::peer_mismatch(ctx.client_capabilities().as_ref())
        {
            return Ok(CallToolResult::structured_error(json!({"code":"fleet_protocol_mismatch","effect":"none","message":message})).into());
        }
        let mut result = self
            .app
            .call(identity, parsed.request)
            .await
            .unwrap_or_else(|| {
                CallToolResult::structured_error(json!({"code":"unsupported","effect":"none"}))
            });
        if discovery && let Some(content) = result.structured_content.as_mut() {
            herder::compatibility::advertise_instances(content);
        }
        Ok(deprecated_result(result, deprecated).into())
    }
}

fn deprecated_result(mut result: CallToolResult, deprecated: Option<Value>) -> CallToolResult {
    if let Some(deprecated) = deprecated
        && let Some(value) = result.structured_content.as_mut()
    {
        catalog::with_deprecation(value, &deprecated);
    }
    result
}
fn require_identity(ctx: &RequestContext<RoleServer>) -> Result<&ConnectionIdentity, ErrorData> {
    ctx.extensions
        .get::<axum::http::request::Parts>()
        .and_then(|p| p.extensions.get::<VerifiedRequest>())
        .map(|v| &v.0)
        .ok_or_else(|| ErrorData::invalid_request("authenticated request context required", None))
}

fn dispatch_error_message(name: &str, error: &catalog::DispatchError) -> String {
    match error {
        catalog::DispatchError::UnknownTool => format!("unknown tool `{name}`"),
        catalog::DispatchError::InvalidInput(error) => {
            format!("invalid arguments for `{name}`: {error}")
        }
        catalog::DispatchError::InvalidArguments(message) => message.clone(),
        catalog::DispatchError::UnclassifiedAction => {
            format!("invalid arguments for `{name}`: action is missing or unsupported")
        }
    }
}

/// Compose a fresh server with one trusted authority and application. All HTTP
/// methods pass the authority gate. MCP 2026-07-28 uses the sessionless lifecycle.
pub fn router(
    authority: Arc<dyn OAuthAuthority>,
    policy: OAuthPolicy,
    app: Arc<dyn ApplicationPort>,
) -> Router {
    let factory = move || Ok(HttpServer { app: app.clone() });
    let service: StreamableHttpService<HttpServer, LocalSessionManager> =
        StreamableHttpService::new(
            factory,
            Default::default(),
            StreamableHttpServerConfig::default()
                .with_json_response(true)
                .with_legacy_session_mode(false),
        );
    let challenge = bearer_challenge(&policy).unwrap_or_else(|| HeaderValue::from_static("Bearer"));
    Router::new()
        .nest_service("/mcp", service)
        .merge(fleet_api::routes())
        .layer(middleware::from_fn_with_state(
            AuthState {
                authority,
                policy,
                challenge,
            },
            authorize,
        ))
}

#[cfg(test)]
mod dispatch_error_tests {
    use super::dispatch_error_message;
    use herder::mcp::catalog::DispatchError;

    #[test]
    fn dispatch_errors_name_the_tool_and_reason() {
        let cases = [
            (DispatchError::UnknownTool, "unknown tool `missing`"),
            (
                DispatchError::InvalidArguments("tool x does not accept action".into()),
                "tool x does not accept action",
            ),
            (
                DispatchError::UnclassifiedAction,
                "invalid arguments for `missing`: action is missing or unsupported",
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(dispatch_error_message("missing", &error), expected);
        }
    }

    #[test]
    fn serde_input_errors_keep_the_parser_reason() {
        let error = serde_json::from_str::<u64>("\"text\"").unwrap_err();
        let message = dispatch_error_message("job_get", &DispatchError::InvalidInput(error));
        assert!(message.starts_with("invalid arguments for `job_get`: invalid type"));
    }
}
