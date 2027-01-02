//! A single authenticated connection bound to one configured OpenCode instance.
//!
//! The connection reads OpenCode's generated API description before it is
//! exposed to operations. It never selects an instance from a global service
//! or follows a compatibility endpoint implicitly.

use std::{collections::HashMap, fmt, time::Duration};

use reqwest::{Client, Method, StatusCode, Url};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use super::background_jobs::{JOBS_PATH, QUIET_CANCEL_ROUTE};

use crate::{config::Profile, domain::address::InstanceRef};

/// OpenCode 2.x serves its description at the first path. OpenCode 1.x answers
/// it with the web app and serves the description at the second.
const DESCRIPTION_PATHS: [&str; 2] = ["openapi.json", "doc"];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Credentials are supplied by the caller after resolving the profile's
/// protected secret reference. Debug output never includes the password.
#[derive(Clone)]
pub struct OpenCodeAuth {
    username: String,
    password: String,
}

impl OpenCodeAuth {
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> Self {
        Self {
            username: username.into(),
            password: password.into(),
        }
    }
}

impl fmt::Debug for OpenCodeAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenCodeAuth")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenCodeConnectionError {
    MissingEndpoint,
    InvalidEndpoint,
    Unauthorized,
    IncompatibleApi,
    HttpStatus(u16),
    Transport,
    InvalidDescription,
    InvalidRequestId,
    InvalidTimeout,
}

impl fmt::Display for OpenCodeConnectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingEndpoint => f.write_str("OpenCode profile has no endpoint"),
            Self::InvalidEndpoint => f.write_str("OpenCode profile endpoint is invalid"),
            Self::Unauthorized => f.write_str("OpenCode endpoint rejected the configured identity"),
            Self::IncompatibleApi => {
                f.write_str("OpenCode endpoint lacks required session/event routes")
            }
            Self::HttpStatus(status) => write!(f, "OpenCode endpoint returned HTTP {status}"),
            Self::Transport => f.write_str("OpenCode endpoint could not be reached"),
            Self::InvalidDescription => {
                f.write_str("OpenCode endpoint returned an invalid API description")
            }
            Self::InvalidRequestId => f.write_str("OpenCode request ID must not be empty"),
            Self::InvalidTimeout => {
                f.write_str("OpenCode request timeout must be greater than zero")
            }
        }
    }
}

impl std::error::Error for OpenCodeConnectionError {}

/// API capabilities confirmed from this exact instance's OpenAPI document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeApiDescription {
    pub openapi_version: String,
    pub has_session_list: bool,
    pub has_session_create: bool,
    pub has_event_stream: bool,
    pub has_synthetic_queue: bool,
    pub has_session_interrupt: bool,
    pub has_quiet_job_cancel: bool,
    /// The prompt route takes `{"prompt":{"text"},"delivery"}` (OpenCode 1.x)
    /// instead of `{"text","delivery","metadata"}`.
    pub nested_prompt: bool,
}

impl OpenCodeApiDescription {
    /// The body this instance accepts for a prompt written in the 2.x shape.
    /// OpenCode 1.x refuses unknown keys, so the metadata stays with Herder.
    pub fn prompt_body(&self, flat: &Value) -> Value {
        if self.nested_prompt {
            json!({"prompt": {"text": flat["text"]}, "delivery": flat["delivery"]})
        } else {
            flat.clone()
        }
    }
}

/// Only a path without a description sends the reader to the next one; a refusal
/// or a lost connection says nothing about where the description lives.
fn described_elsewhere(answer: &Result<OpenCodeApiDescription, OpenCodeConnectionError>) -> bool {
    matches!(
        answer,
        Err(OpenCodeConnectionError::InvalidDescription | OpenCodeConnectionError::HttpStatus(404))
    )
}

/// Routes advertised by one OpenAPI document; `None` when it is not one.
fn describe(document: &[u8]) -> Option<OpenCodeApiDescription> {
    let wire: ApiDescriptionWire = serde_json::from_slice(document).ok()?;
    let route = |path: &str, method: &str| wire.paths.get(path).and_then(|m| m.get(method));
    let nested_prompt = route("/api/session/{sessionID}/prompt", "post")
        .and_then(|post| post.pointer("/requestBody/content/application~1json/schema/required"))
        .and_then(Value::as_array)
        .is_some_and(|required| required.iter().any(|key| key == "prompt"));
    let has_quiet_job_cancel = route(JOBS_PATH, "get").is_some()
        && route(QUIET_CANCEL_ROUTE, "post")
            .and_then(|op| op["parameters"].as_array())
            .is_some_and(|params| params.iter().any(|p| p["name"] == "quiet" && p["in"] == "query"));
    Some(OpenCodeApiDescription {
        has_session_list: route("/api/session", "get").is_some(),
        has_session_create: route("/api/session", "post").is_some(),
        has_event_stream: route("/api/event", "get").is_some(),
        has_synthetic_queue: route("/api/session/{sessionID}/synthetic", "post").is_some(),
        has_session_interrupt: route("/api/session/{sessionID}/interrupt", "post").is_some(),
        has_quiet_job_cancel,
        nested_prompt,
        openapi_version: wire.openapi,
    })
}

/// HTTP client and native identity for exactly one configured instance.
#[derive(Clone)]
pub struct OpenCodeConnection {
    instance: InstanceRef,
    endpoint: Url,
    client: Client,
    auth: Option<OpenCodeAuth>,
    api: OpenCodeApiDescription,
    request_timeout: Duration,
}

impl fmt::Debug for OpenCodeConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenCodeConnection")
            .field("instance", &self.instance)
            .field("endpoint", &self.endpoint)
            .field("auth", &self.auth.as_ref().map(|_| "[CONFIGURED]"))
            .field("api", &self.api)
            .field("request_timeout", &self.request_timeout)
            .finish()
    }
}

#[derive(Deserialize)]
struct ApiDescriptionWire {
    openapi: String,
    paths: HashMap<String, HashMap<String, Value>>,
}

impl OpenCodeConnection {
    /// Open the configured profile and verify its session and event routes.
    /// The only network requests are read-only GETs of the API description.
    pub async fn open(
        instance: InstanceRef,
        profile: &Profile,
        auth: Option<OpenCodeAuth>,
    ) -> Result<Self, OpenCodeConnectionError> {
        Self::open_with_requirements(instance, profile, auth, true).await
    }

    /// Open an explicitly selected instance for read-only session inspection.
    ///
    /// This variant deliberately requires only the v2 session-list route. It
    /// does not require a create route or an event stream because a read-only
    /// external adapter must remain usable against a server that exposes no
    /// mutation capability. All subsequent requests still pass through the
    /// request builder, which rejects every path outside /api/.
    pub async fn open_read_only(
        instance: InstanceRef,
        profile: &Profile,
        auth: Option<OpenCodeAuth>,
    ) -> Result<Self, OpenCodeConnectionError> {
        Self::open_with_requirements(instance, profile, auth, false).await
    }

    async fn open_with_requirements(
        instance: InstanceRef,
        profile: &Profile,
        auth: Option<OpenCodeAuth>,
        require_mutation_routes: bool,
    ) -> Result<Self, OpenCodeConnectionError> {
        let raw_endpoint = profile
            .endpoint
            .as_deref()
            .ok_or(OpenCodeConnectionError::MissingEndpoint)?;
        let endpoint =
            Url::parse(raw_endpoint).map_err(|_| OpenCodeConnectionError::InvalidEndpoint)?;
        if !matches!(endpoint.scheme(), "http" | "https")
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.query().is_some()
            || endpoint.fragment().is_some()
        {
            return Err(OpenCodeConnectionError::InvalidEndpoint);
        }

        let client = Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            // Scoped native calls also run on short-lived blocking runtimes.
            // A pooled connection can still depend on the caller's runtime.
            .pool_max_idle_per_host(0)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| OpenCodeConnectionError::Transport)?;
        let connection = Self {
            instance,
            endpoint,
            client,
            auth,
            request_timeout: REQUEST_TIMEOUT,
            api: OpenCodeApiDescription {
                openapi_version: String::new(),
                has_session_list: false,
                has_session_create: false,
                has_event_stream: false,
                has_synthetic_queue: false,
                has_session_interrupt: false,
                has_quiet_job_cancel: false,
                nested_prompt: false,
            },
        };

        let api = connection.read_api().await?;
        if !api.has_session_list
            || require_mutation_routes && (!api.has_session_create || !api.has_event_stream)
        {
            return Err(OpenCodeConnectionError::IncompatibleApi);
        }

        Ok(Self { api, ..connection })
    }

    /// Read the current advertised routes from the same authenticated instance.
    pub async fn read_api(&self) -> Result<OpenCodeApiDescription, OpenCodeConnectionError> {
        let mut answer = Err(OpenCodeConnectionError::InvalidDescription);
        for path in DESCRIPTION_PATHS {
            answer = self.read_description(path).await;
            if !described_elsewhere(&answer) {
                break;
            }
        }
        answer
    }

    async fn read_description(
        &self,
        path: &str,
    ) -> Result<OpenCodeApiDescription, OpenCodeConnectionError> {
        let url = self
            .endpoint
            .join(path)
            .map_err(|_| OpenCodeConnectionError::InvalidEndpoint)?;
        let mut request = self
            .client
            .request(Method::GET, url)
            .timeout(CONNECT_TIMEOUT);
        if let Some(auth) = &self.auth {
            request = request.basic_auth(&auth.username, Some(&auth.password));
        }
        let response = request
            .send()
            .await
            .map_err(|_| OpenCodeConnectionError::Transport)?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(OpenCodeConnectionError::Unauthorized);
        }
        if !response.status().is_success() {
            return Err(OpenCodeConnectionError::HttpStatus(
                response.status().as_u16(),
            ));
        }
        let document = response
            .bytes()
            .await
            .map_err(|_| OpenCodeConnectionError::InvalidDescription)?;
        describe(&document).ok_or(OpenCodeConnectionError::InvalidDescription)
    }

    pub fn instance(&self) -> &InstanceRef {
        &self.instance
    }

    pub fn api(&self) -> &OpenCodeApiDescription {
        &self.api
    }

    pub fn endpoint(&self) -> &Url {
        &self.endpoint
    }

    pub fn request_timeout(&self) -> Duration {
        self.request_timeout
    }

    pub fn with_request_timeout(
        mut self,
        timeout: Duration,
    ) -> Result<Self, OpenCodeConnectionError> {
        if timeout.is_zero() {
            return Err(OpenCodeConnectionError::InvalidTimeout);
        }
        self.request_timeout = timeout;
        Ok(self)
    }

    pub fn request(
        &self,
        request_id: impl Into<String>,
        method: Method,
        path: &str,
    ) -> Result<OpenCodeRequest, OpenCodeConnectionError> {
        let request_id = request_id.into();
        if request_id.trim().is_empty() {
            return Err(OpenCodeConnectionError::InvalidRequestId);
        }
        let relative = path
            .strip_prefix('/')
            .ok_or(OpenCodeConnectionError::InvalidEndpoint)?;
        if !relative.starts_with("api/") {
            return Err(OpenCodeConnectionError::InvalidEndpoint);
        }
        let url = self
            .endpoint
            .join(relative)
            .map_err(|_| OpenCodeConnectionError::InvalidEndpoint)?;
        let mut request = self.client.request(method, url);
        if let Some(auth) = &self.auth {
            request = request.basic_auth(&auth.username, Some(&auth.password));
        }
        Ok(OpenCodeRequest {
            request_id,
            request,
            timeout: self.request_timeout,
        })
    }

    /// Open the instance-wide event stream. Unlike bounded operations, this
    /// request intentionally has no response timeout; callers own reconnects.
    pub async fn subscribe_events(&self) -> Result<reqwest::Response, OpenCodeConnectionError> {
        let url = self
            .endpoint
            .join("api/event")
            .map_err(|_| OpenCodeConnectionError::InvalidEndpoint)?;
        let mut request = self.client.get(url);
        if let Some(auth) = &self.auth {
            request = request.basic_auth(&auth.username, Some(&auth.password));
        }
        let response = request
            .send()
            .await
            .map_err(|_| OpenCodeConnectionError::Transport)?;
        if response.status() == StatusCode::UNAUTHORIZED {
            return Err(OpenCodeConnectionError::Unauthorized);
        }
        if !response.status().is_success() {
            return Err(OpenCodeConnectionError::HttpStatus(
                response.status().as_u16(),
            ));
        }
        Ok(response)
    }
}

/// Transport outcome for one correlated native request. A timeout or an
/// interrupted response is uncertain and must be reconciled, never resent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenCodeRequestFailure {
    DefinitelyNotSent,
    OutcomeUnknown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenCodeRequestError {
    pub request_id: String,
    pub failure: OpenCodeRequestFailure,
}

impl fmt::Display for OpenCodeRequestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.failure {
            OpenCodeRequestFailure::DefinitelyNotSent => write!(
                f,
                "OpenCode request {} was not sent because the endpoint could not be reached",
                self.request_id
            ),
            OpenCodeRequestFailure::OutcomeUnknown => write!(
                f,
                "OpenCode request {} has an unknown outcome; reconcile its native receipt before any retry",
                self.request_id
            ),
        }
    }
}

impl std::error::Error for OpenCodeRequestError {}

/// Request builder that keeps its caller-supplied correlation ID through the
/// transport result and applies one bounded timeout without retrying. For
/// prompt mutations, the operation must also place the ID in the native prompt
/// `id` field; this local correlation value is not sent as an invented header.
pub struct OpenCodeRequest {
    request_id: String,
    request: reqwest::RequestBuilder,
    timeout: Duration,
}

impl OpenCodeRequest {
    pub fn json<T: Serialize + ?Sized>(mut self, body: &T) -> Self {
        self.request = self.request.json(body);
        self
    }

    pub async fn send(self) -> Result<OpenCodeResponse, OpenCodeRequestError> {
        let request_id = self.request_id;
        let response = self
            .request
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|error| OpenCodeRequestError {
                request_id: request_id.clone(),
                failure: if error.is_connect() {
                    OpenCodeRequestFailure::DefinitelyNotSent
                } else {
                    OpenCodeRequestFailure::OutcomeUnknown
                },
            })?;
        Ok(OpenCodeResponse {
            request_id,
            response,
        })
    }
}

/// HTTP response tied to the request that produced it. HTTP status remains
/// visible to the operation layer; transport success is not business success.
pub struct OpenCodeResponse {
    request_id: String,
    response: reqwest::Response,
}

mod response;

#[cfg(test)]
mod description_tests {
    use super::*;

    fn document(prompt_schema: Value) -> Vec<u8> {
        json!({"openapi":"3.1.0","paths":{
            "/api/session":{"get":{},"post":{}},
            "/api/session/{sessionID}/prompt":{"post":{"requestBody":{"content":{
                "application/json":{"schema":prompt_schema}}}}}}})
        .to_string()
        .into_bytes()
    }

    #[test]
    fn only_a_missing_description_is_looked_for_elsewhere() {
        use OpenCodeConnectionError::*;
        for (error, expected) in [
            (InvalidDescription, true),
            (HttpStatus(404), true),
            (HttpStatus(500), false),
            (Unauthorized, false),
            (Transport, false),
        ] {
            assert_eq!(described_elsewhere(&Err(error.clone())), expected, "{error}");
        }
        assert!(!described_elsewhere(&Ok(describe(&document(json!({}))).unwrap())));
    }

    #[test]
    fn a_web_page_is_not_a_description() {
        assert_eq!(describe(b"<!doctype html>"), None);
        assert_eq!(describe(b"{}"), None);
    }

    #[test]
    fn quiet_cancellation_requires_the_list_and_the_quiet_query_parameter() {
        let paths = json!({
            (JOBS_PATH): {"get":{}},
            (QUIET_CANCEL_ROUTE): {"post":{"parameters":[{"in":"query","name":"quiet"}]}},
            "/api/session/{sessionID}/interrupt": {"post":{}}
        });
        for (remove, quiet, interrupt) in [
            (None, true, true),
            (Some(JOBS_PATH), false, true),
            (Some(QUIET_CANCEL_ROUTE), false, true),
            (Some("/api/session/{sessionID}/interrupt"), true, false),
        ] {
            let mut paths = paths.clone();
            if let Some(path) = remove {
                paths.as_object_mut().unwrap().remove(path);
            }
            let api = describe(json!({"openapi":"3.1.0","paths":paths}).to_string().as_bytes()).unwrap();
            assert_eq!(api.has_quiet_job_cancel, quiet);
            assert_eq!(api.has_session_interrupt, interrupt);
        }
        let mut paths = paths;
        paths[QUIET_CANCEL_ROUTE]["post"] = json!({});
        let api = describe(json!({"openapi":"3.1.0","paths":paths}).to_string().as_bytes()).unwrap();
        assert!(!api.has_quiet_job_cancel);
    }

    #[test]
    fn the_prompt_body_follows_the_advertised_schema() {
        let flat = json!({"text":"m","delivery":"queue","metadata":{"agentHerderInputId":"k"}});
        let v2 = describe(&document(json!({"required":["text"]}))).unwrap();
        assert!(v2.has_session_create && !v2.has_event_stream);
        assert_eq!(v2.prompt_body(&flat), flat);
        let v1 = describe(&document(json!({"required":["prompt"]}))).unwrap();
        assert_eq!(
            v1.prompt_body(&flat),
            json!({"prompt":{"text":"m"},"delivery":"queue"})
        );
    }
}
