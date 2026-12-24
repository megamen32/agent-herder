//! One-shot ZCode native session creation: the orchestration edge.
//!
//! A successful RPC is accepted only when its matching response contains the
//! exact native session ID. Once `createSession` may have been written, every
//! transport/protocol ambiguity is `Unknown`; this module never retries.
//!
//! Every decision before that write (request validation, project mapping, MCP
//! selection, pin verification, argument shape) is pure and lives in the
//! `create_args`, `create_project`, `create_mcp` and `create_model` modules.
//! This file only performs the RPC edges around those decisions.

use serde_json::{Value, json};

use crate::{
    adapters::zcode::{
        connection::{ZcodeConnection, ZcodeConnectionError, ZcodeInstance},
        create::ZcodeCreateTransport,
        create_args::{SessionRequest, rename_args, session_args, session_id, validate_request},
        create_mcp::gptadmin_mcp_servers,
        create_model::{unavailable, verify_pin},
        create_project::{NativeProject, not_open_as_project, resolve_project},
    },
    application::target::NativeCreateOutcome,
};

/// One create attempt. `pin` is the owner's verified `AHAP_ZCODE_CREATE_MODEL`, if any.
pub struct CreateRequest<'a> {
    pub workspace_path: &'a str,
    pub request_key: &'a str,
    pub title: &'a str,
    pub specification: &'a str,
    pub pin: Option<&'a str>,
}

fn refused(reason: impl Into<String>) -> NativeCreateOutcome {
    NativeCreateOutcome::DefinitelyNotSent {
        reason: reason.into(),
    }
}

/// Everything a create request needs from the native side before the single write.
pub(crate) struct Prepared {
    pub(crate) project: NativeProject,
    pub(crate) mcp_servers: Vec<Value>,
    pub(crate) model: Option<Value>,
}

/// Reads native state and applies the pure decisions. Any error here precedes the write.
pub(crate) async fn prepare<T: ZcodeCreateTransport>(
    request: &CreateRequest<'_>,
    transport: &mut T,
) -> Result<Prepared, String> {
    let tree = transport
        .call("project", "readTree", json!([]))
        .await
        .map_err(|_| "ZCode native project mapping is unavailable".to_owned())?;
    let project = resolve_project(&tree, request.workspace_path)
        .map_err(|reason| not_open_as_project(request.workspace_path, reason))?;
    let directory = transport
        .call(
            "mcp-sync",
            "loadMcpFromUserDirectory",
            json!([{"workspacePath": request.workspace_path}]),
        )
        .await
        .map_err(|_| "ZCode MCP directory is unavailable".to_owned())?;
    let mcp_servers =
        gptadmin_mcp_servers(&directory, request.workspace_path).map_err(str::to_owned)?;
    let model = match request.pin {
        None => None,
        Some(pin) => {
            let view = transport
                .call("model-selection", "getView", json!([]))
                .await
                .map_err(|_| "ZCode model registry is unavailable".to_owned())?;
            Some(verify_pin(pin, &view).map_err(|_| unavailable(pin, &view))?)
        }
    };
    Ok(Prepared {
        project,
        mcp_servers,
        model,
    })
}

/// Creates one empty deferred draft. `specification` is deliberately not sent
/// as a prompt; this API call creates a session and does not submit user input.
pub async fn create_once<T: ZcodeCreateTransport>(
    instance: &ZcodeInstance,
    request: &CreateRequest<'_>,
    transport: &mut T,
) -> NativeCreateOutcome {
    if let Err(reason) = validate_request(
        request.workspace_path,
        request.request_key,
        request.title,
        request.specification,
    ) {
        return refused(reason);
    }

    // Failure here is known to precede the createSession write.
    if transport.initialize(request.workspace_path).await.is_err() {
        return refused("ZCode instance initialization failed before create");
    }

    let prepared = match prepare(request, transport).await {
        Ok(prepared) => prepared,
        Err(reason) => return refused(reason),
    };

    let args = session_args(&SessionRequest {
        workspace: request.workspace_path,
        request_key: request.request_key,
        title: request.title,
        project_root: &prepared.project.root,
        project_id: &prepared.project.id,
        mcp_servers: &prepared.mcp_servers,
        model: prepared.model.as_ref(),
    });
    let payload = match transport.create_session(args).await {
        Ok(payload) => payload,
        Err(_) => return NativeCreateOutcome::Unknown,
    };
    let Some(native_session_id) = session_id(&payload) else {
        // A response without a valid ID may still follow a successful create.
        return NativeCreateOutcome::Unknown;
    };

    // The title is best-effort once the exact native ID is confirmed: a failed
    // renameTask keeps the creation receipt (fail open) and never retries the create.
    let _ = transport
        .call(
            "zcode-task",
            "renameTask",
            json!([rename_args(
                request.workspace_path,
                native_session_id,
                request.title
            )]),
        )
        .await;

    NativeCreateOutcome::Confirmed {
        request_key: request.request_key.to_owned(),
        instance: instance.reference.clone(),
        native_session_id: native_session_id.to_owned(),
        parent_ref: None,
    }
}

/// Open only the supervisor registered for this exact instance. No process is
/// started and no alternate profile is selected.
pub async fn create_on_instance(
    instance: ZcodeInstance,
    request: &CreateRequest<'_>,
) -> NativeCreateOutcome {
    if let Err(reason) = validate_request(
        request.workspace_path,
        request.request_key,
        request.title,
        request.specification,
    ) {
        return refused(reason);
    }
    let mut connection = match ZcodeConnection::open(instance.clone()).await {
        Ok(connection) => connection,
        Err(_) => {
            return refused("selected ZCode instance unavailable before create");
        }
    };
    create_once(&instance, request, &mut connection).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::address::{InstanceRef, NodeRef};
    use std::{collections::HashMap, path::PathBuf};

    const WORKSPACE: &str = "/workspace/project";

    /// Canned responses keyed by `service.method`; unknown calls fail as protocol errors.
    struct FakeTransport {
        init_result: Result<(), ZcodeConnectionError>,
        responses: HashMap<String, Result<Value, ZcodeConnectionError>>,
        calls: Vec<(String, Value)>,
    }

    impl ZcodeCreateTransport for FakeTransport {
        async fn initialize(&mut self, _workspace: &str) -> Result<(), ZcodeConnectionError> {
            self.init_result.clone()
        }

        async fn call(
            &mut self,
            service: &str,
            method: &str,
            params: Value,
        ) -> Result<Value, ZcodeConnectionError> {
            let key = format!("{service}.{method}");
            self.calls.push((key.clone(), params));
            self.responses
                .get(&key)
                .cloned()
                .unwrap_or(Err(ZcodeConnectionError::ProtocolError))
        }
    }

    fn instance() -> ZcodeInstance {
        ZcodeInstance::new(
            InstanceRef {
                node: NodeRef("test-node".into()),
                instance_id: "test-instance".into(),
            },
            PathBuf::from("/tmp/zcode-test-instance"),
        )
        .unwrap()
    }

    fn project_tree() -> Value {
        json!({"projects": [{"id": "project-1", "hostId": "host-a",
            "roots": [{"rootPath": WORKSPACE}]}]})
    }

    fn happy() -> FakeTransport {
        FakeTransport {
            init_result: Ok(()),
            calls: vec![],
            responses: HashMap::from([
                ("project.readTree".to_owned(), Ok(project_tree())),
                (
                    "mcp-sync.loadMcpFromUserDirectory".to_owned(),
                    Ok(json!({"servers": []})),
                ),
                (
                    "zcode-agent.createSession".to_owned(),
                    Ok(json!({"session": {"sessionId": "native-exact-42"}})),
                ),
                ("zcode-task.renameTask".to_owned(), Ok(json!({}))),
            ]),
        }
    }

    fn with(
        mut transport: FakeTransport,
        key: &str,
        result: Result<Value, ZcodeConnectionError>,
    ) -> FakeTransport {
        transport.responses.insert(key.to_owned(), result);
        transport
    }

    fn request(pin: Option<&str>) -> CreateRequest<'_> {
        CreateRequest {
            workspace_path: WORKSPACE,
            request_key: "request-42",
            title: "owned",
            specification: "task text",
            pin,
        }
    }

    fn calls_to<'a>(transport: &'a FakeTransport, key: &str) -> Vec<&'a Value> {
        transport
            .calls
            .iter()
            .filter(|(call, _)| call == key)
            .map(|(_, params)| params)
            .collect()
    }

    fn create_args(transport: &FakeTransport) -> Value {
        calls_to(transport, "zcode-agent.createSession")[0][0].clone()
    }

    fn gptadmin_row() -> Value {
        json!({"servers": [{"name": "gptadmin", "scope": "user", "enabled": true,
            "config": {"type": "http", "url": "https://mcp.example.com/mcp", "headers": {}}}]})
    }

    fn view() -> Value {
        json!({"providers": [{"providerId": "provider", "models": [{"modelId": "model",
            "config": {"optionSpecs": {"reasoningLevel": {"values": ["disabled", "enabled"]}}}}]}]})
    }

    #[tokio::test]
    async fn confirms_exact_id_with_project_and_never_sends_specification() {
        let mut transport = happy();
        let outcome = create_once(&instance(), &request(None), &mut transport).await;
        assert!(matches!(
            outcome,
            NativeCreateOutcome::Confirmed { ref native_session_id, ref request_key, .. }
            if native_session_id == "native-exact-42" && request_key == "request-42"
        ));
        assert_eq!(calls_to(&transport, "zcode-agent.createSession").len(), 1);
        let args = create_args(&transport);
        assert_eq!(args["projectId"], "project-1");
        assert_eq!(args["persistence"], "deferred");
        assert!(args.get("prompt").is_none());
        assert!(args.get("specification").is_none());
        let rename = calls_to(&transport, "zcode-task.renameTask")[0][0].clone();
        assert_eq!(rename["taskId"], "native-exact-42");
        assert_eq!(rename["title"], "owned");
    }

    #[tokio::test]
    async fn project_mapping_failure_is_not_sent() {
        let ambiguous = json!({"projects": [
            {"id": "p1", "hostId": "h", "roots": [{"rootPath": WORKSPACE}]},
            {"id": "p2", "hostId": "h", "roots": [{"rootPath": WORKSPACE}]}]});
        for transport in [
            with(
                happy(),
                "project.readTree",
                Err(ZcodeConnectionError::ProtocolError),
            ),
            with(happy(), "project.readTree", Ok(ambiguous)),
        ] {
            let mut transport = transport;
            let outcome = create_once(&instance(), &request(None), &mut transport).await;
            assert!(matches!(
                outcome,
                NativeCreateOutcome::DefinitelyNotSent { .. }
            ));
            assert!(calls_to(&transport, "zcode-agent.createSession").is_empty());
        }
    }

    #[tokio::test]
    async fn mcp_directory_failure_or_invalid_entry_is_not_sent() {
        let invalid = json!({"servers": [{"name": "gptadmin", "scope": "user", "enabled": true,
            "config": {"type": "http", "url": "http://mcp.example.com/mcp", "headers": {}}}]});
        for transport in [
            with(
                happy(),
                "mcp-sync.loadMcpFromUserDirectory",
                Err(ZcodeConnectionError::TimedOut),
            ),
            with(happy(), "mcp-sync.loadMcpFromUserDirectory", Ok(invalid)),
        ] {
            let mut transport = transport;
            let outcome = create_once(&instance(), &request(None), &mut transport).await;
            assert!(matches!(
                outcome,
                NativeCreateOutcome::DefinitelyNotSent { .. }
            ));
            assert!(calls_to(&transport, "zcode-agent.createSession").is_empty());
        }
    }

    #[tokio::test]
    async fn gptadmin_mcp_entry_is_sent_in_create_args() {
        let mut transport = with(
            happy(),
            "mcp-sync.loadMcpFromUserDirectory",
            Ok(gptadmin_row()),
        );
        let outcome = create_once(&instance(), &request(None), &mut transport).await;
        assert!(matches!(outcome, NativeCreateOutcome::Confirmed { .. }));
        assert_eq!(create_args(&transport)["mcpServers"][0]["name"], "gptadmin");
    }

    #[tokio::test]
    async fn pinned_model_is_verified_and_sent_with_its_reasoning_level() {
        let mut transport = with(happy(), "model-selection.getView", Ok(view()));
        let outcome = create_once(
            &instance(),
            &request(Some("provider/model$enabled")),
            &mut transport,
        )
        .await;
        assert!(matches!(outcome, NativeCreateOutcome::Confirmed { .. }));
        let args = create_args(&transport);
        assert_eq!(
            args["model"],
            json!({"providerId": "provider", "modelId": "model", "options": {"reasoningLevel": "enabled"}})
        );
        assert_eq!(args["thoughtLevel"], "enabled");
    }

    #[tokio::test]
    async fn unavailable_pin_is_not_sent() {
        let mut transport = with(happy(), "model-selection.getView", Ok(view()));
        let outcome = create_once(
            &instance(),
            &request(Some("provider/model$missing")),
            &mut transport,
        )
        .await;
        assert!(matches!(
            outcome,
            NativeCreateOutcome::DefinitelyNotSent { .. }
        ));
        assert!(calls_to(&transport, "zcode-agent.createSession").is_empty());
    }

    #[tokio::test]
    async fn create_error_is_unknown_and_never_retried_or_renamed() {
        let mut transport = with(
            happy(),
            "zcode-agent.createSession",
            Err(ZcodeConnectionError::OutcomeUnknown),
        );
        let outcome = create_once(&instance(), &request(None), &mut transport).await;
        assert!(matches!(outcome, NativeCreateOutcome::Unknown));
        assert_eq!(calls_to(&transport, "zcode-agent.createSession").len(), 1);
        assert!(calls_to(&transport, "zcode-task.renameTask").is_empty());
    }

    #[tokio::test]
    async fn create_response_without_a_valid_id_is_unknown() {
        let mut transport = with(
            happy(),
            "zcode-agent.createSession",
            Ok(json!({"session": {"sessionId": " "}})),
        );
        let outcome = create_once(&instance(), &request(None), &mut transport).await;
        assert!(matches!(outcome, NativeCreateOutcome::Unknown));
        assert!(calls_to(&transport, "zcode-task.renameTask").is_empty());
    }

    #[tokio::test]
    async fn rename_failure_keeps_the_confirmed_receipt() {
        let mut transport = with(
            happy(),
            "zcode-task.renameTask",
            Err(ZcodeConnectionError::ProtocolError),
        );
        let outcome = create_once(&instance(), &request(None), &mut transport).await;
        assert!(matches!(
            outcome,
            NativeCreateOutcome::Confirmed { ref native_session_id, .. } if native_session_id == "native-exact-42"
        ));
        assert_eq!(calls_to(&transport, "zcode-agent.createSession").len(), 1);
    }

    #[tokio::test]
    async fn invalid_request_and_initialization_failure_never_create() {
        let mut relative = happy();
        let bad = CreateRequest {
            workspace_path: "relative",
            ..request(None)
        };
        assert!(matches!(
            create_once(&instance(), &bad, &mut relative).await,
            NativeCreateOutcome::DefinitelyNotSent { .. }
        ));
        assert!(relative.calls.is_empty());

        let mut init_failed = happy();
        init_failed.init_result = Err(ZcodeConnectionError::ServerUnavailable);
        assert!(matches!(
            create_once(&instance(), &request(None), &mut init_failed).await,
            NativeCreateOutcome::DefinitelyNotSent { .. }
        ));
        assert!(init_failed.calls.is_empty());
    }

    #[tokio::test]
    async fn health_title_adds_the_tool_allowlist() {
        let mut transport = happy();
        let health = CreateRequest {
            title: "health_probe",
            ..request(None)
        };
        create_once(&instance(), &health, &mut transport).await;
        assert_eq!(create_args(&transport)["toolAllowlist"][0], "Bash");
    }
}
