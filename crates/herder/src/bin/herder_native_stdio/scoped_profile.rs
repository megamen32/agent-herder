//! Trusted local launch profile for an already provisioned scoped authority.
//! Opening does not migrate, create a database, or authorize an MCP caller.
use herder::{
    application::{
        scoped_stop::{ScopedAuthority, session_recovery::RecoveryRunner},
        target_gate::acquire_pinned,
    },
    store::Writer,
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Component, Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    database: PathBuf,
    gate: PathBuf,
    generation: String,
    #[serde(default)]
    owner: Option<OwnerProfile>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FleetPeerProfile {
    pub host: String,
    pub instance: String,
    pub harness: String,
    pub endpoint: String,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    pub relay_target: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerProfile {
    #[serde(
        default = "default_owner_request_limit",
        deserialize_with = "owner_request_limit"
    )]
    pub request_limit: usize,
    #[serde(default)]
    pub fleet_peers: Vec<FleetPeerProfile>,
    /// Explicitly allow metadata inventory of this profile by its owning principal.
    #[serde(default)]
    pub codex_metadata_inventory: bool,
    #[serde(default)]
    pub fresh_remote_codex_authority: bool,
    #[serde(default)]
    pub restrict_cwd: bool,
    /// Trusted parent/caller session supplied by the protected launcher.
    /// This is attribution evidence only and never an authorization grant.
    #[serde(default)]
    pub caller_session: Option<herder::mcp::catalog::DeliveryPeer>,
    /// Text the owner wants in front of every parent notification; a stand
    /// marks its test callbacks with it. Empty in production.
    #[serde(default)]
    pub callback_message_prefix: Option<String>,
    pub principal: String,
    pub node: String,
    pub instance: String,
    pub executable: PathBuf,
    pub code_home: PathBuf,
    pub cwd: PathBuf,
    #[serde(default = "codex_kind")]
    pub kind: String,
    #[serde(default)]
    pub ahap_script: Option<PathBuf>,
    #[serde(default)]
    pub ahap_base_url: Option<String>,
    #[serde(default)]
    pub ahap_env: BTreeMap<String, String>,
    #[serde(default)]
    pub existing_sessions: Vec<herder::application::scoped_stop::enroll::ExistingSessionApproval>,
    #[serde(default)]
    pub codex_recovery: Option<herder::application::scoped_stop::session_recovery::RecoveryProfile>,
    #[serde(default)]
    pub codex_autopilot:
        Option<herder::application::scoped_stop::session_autopilot::AutopilotProfile>,
    #[serde(default)]
    pub opencode_recovery:
        Option<herder::application::scoped_stop::session_recovery::RecoveryProfile>,
    #[serde(default)]
    pub browser_recovery:
        Option<herder::application::scoped_stop::session_recovery::RecoveryProfile>,
}

fn default_owner_request_limit() -> usize {
    herder::mcp::transport::DEFAULT_OWNER_REQUEST_LIMIT
}
fn owner_request_limit<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<usize, D::Error> {
    let value = usize::deserialize(deserializer)?;
    if !(1..=herder::mcp::transport::MAX_OWNER_REQUEST_LIMIT).contains(&value) {
        return Err(serde::de::Error::custom(
            "owner request_limit must be between 1 and 8",
        ));
    }
    Ok(value)
}
impl OwnerProfile {
    pub fn is_extra_harness(&self) -> bool {
        herder::application::scoped_stop::registration::extra_harness_kind(&self.kind)
    }

    /// The protected profile has already selected and validated the child.
    pub fn has_ahap_runner(&self) -> bool {
        self.ahap_script.is_some() || matches!(self.kind.as_str(), "chatgpt" | "zai")
    }

    pub fn has_native_codex_binding(&self) -> bool {
        self.kind == "codex"
            && ["AHAP_CODEX_BIN", "CODEX_HOME", "AHAP_CODEX_CWD"]
                .iter()
                .all(|name| self.ahap_env.contains_key(*name))
    }
}

/// Only adapter configuration crosses the process boundary. Process loader,
/// identity and HOME variables are set by the composition, never this map.
fn allowed_adapter_env(kind: &str, name: &str) -> bool {
    match kind {
        "opencode" => matches!(
            name,
            "AHAP_OPENCODE_PASSWORD" | "AHAP_OPENCODE_MODEL" | "OPENCODE_SERVER_USERNAME"
        ),
        "codex" => matches!(
            name,
            "AHAP_CODEX_SOCKET"
                | "AHAP_CODEX_BIN"
                | "AHAP_CODEX_CWD"
                | "AHAP_CODEX_MODEL"
                | "CODEX_HOME"
                | "OPENCODEX_API_AUTH_TOKEN"
                | "AGENT_HERDER_WORKLOAD_ISOLATION"
        ),
        "zcode" => matches!(
            name,
            "AHAP_ZCODE_SERVER_NODE"
                | "AHAP_ZCODE_SERVER_ENTRY"
                | "AHAP_ZCODE_CWD"
                | "AHAP_ZCODE_TRANSPORT"
                | "AHAP_ZCODE_CREATE_MODEL"
        ),
        "chatgpt" | "zai" => matches!(
            name,
            "AHAP_BROWSER_TRANSPORT"
                | "AHAP_BEZBROWSER_CONFIG"
                | "AHAP_BROWSER_PAGE_ID"
                | "AHAP_BROWSER_ACCOUNT_SCOPE"
                | "AHAP_BROWSER_CDP_WS_URL"
                | "AHAP_BROWSER_CDP_CONTEXT_ID"
                | "AHAP_BROWSER_CDP_TARGET_ID"
                | "AHAP_BROWSER_VIBE_TARGET"
                | "AHAP_BROWSER_VIBE_SESSION_ID"
                | "AHAP_BROWSER_VIBE_RELAY_PORT"
                | "AHAP_BROWSER_VIBE_STATE_DIR"
                | "AHAP_BROWSER_MCP_URL"
                | "AHAP_BROWSER_MCP_PROFILE_FILE"
                | "AGENT_HERDER_MAC_MINI_SSH_TARGET"
                | "AGENT_HERDER_MAC_MINI_CHROME_GATEWAY_SCRIPT"
                | "AGENT_HERDER_MAC_MINI_CHROME_GATEWAY_URL"
                | "AGENT_HERDER_VIBE_MAC_SSH_TARGET"
                | "AGENT_HERDER_VIBE_MAC_NODE_PATH"
                | "AGENT_HERDER_VIBE_MAC_CLI_PATH"
                | "AGENT_HERDER_VIBE_SERVER_CLI_PATH"
                | "AHAP_USERIO_ENDPOINT"
                | "AHAP_USERIO_AGENT_ID"
                | "AHAP_USERIO_INSTANCE_ID"
                | "AHAP_USERIO_ACCOUNT_SCOPE"
                | "AHAP_USERIO_ACCESS_TOKEN_FILE"
                | "AHAP_USERIO_TOKEN_FILE"
                | "AHAP_USERIO_CONNECTION_ID"
                | "AHAP_USERIO_PRINCIPAL_ID"
        ),
        _ => false,
    }
}

/// Validate the fixed installed Vibe child binding before an AHAP process is
/// started. No command, loader override, implicit session or transport fallback
/// is accepted through the profile.
fn invalid_browser_binding() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid browser binding")
}

fn validate_codex_native_binding(owner: &OwnerProfile) -> io::Result<()> {
    if owner.kind != "codex" || owner.ahap_script.is_none() {
        return Ok(());
    }
    let has_binding = ["AHAP_CODEX_BIN", "CODEX_HOME", "AHAP_CODEX_CWD"]
        .iter()
        .any(|name| owner.ahap_env.contains_key(*name));
    if !has_binding {
        return Ok(());
    }
    let executable = owner
        .ahap_env
        .get("AHAP_CODEX_BIN")
        .map(PathBuf::from)
        .ok_or_else(invalid_browser_binding)?;
    trusted_executable(&executable)?;
    for name in ["CODEX_HOME", "AHAP_CODEX_CWD"] {
        let path = owner
            .ahap_env
            .get(name)
            .map(PathBuf::from)
            .ok_or_else(invalid_browser_binding)?;
        if !path.is_absolute()
            || !path.is_dir()
            || path
                .components()
                .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
        {
            return Err(invalid_browser_binding());
        }
    }
    Ok(())
}

fn valid_sha256_scope(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn validate_native_browser(owner: &OwnerProfile) -> io::Result<()> {
    trusted_executable(&owner.executable)?;
    if owner.ahap_base_url.is_some()
        || !matches!(
            owner.executable.file_name().and_then(|name| name.to_str()),
            Some("herder_native_stdio" | "herder-browser")
        )
        || owner.executable.metadata()?.mode() & 0o111 == 0
    {
        return Err(invalid_browser_binding());
    }
    herder::adapters::browser::validate_native_browser_env(&owner.ahap_env)
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))
}

fn valid_browser_instance_id(value: &str) -> bool {
    let Some(uuid) = value.strip_prefix("browser-") else {
        return false;
    };
    let groups = [8usize, 4, 4, 4, 12];
    let mut parts = uuid.split('-');
    groups.iter().all(|length| {
        parts.next().is_some_and(|part| {
            part.len() == *length
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
    }) && parts.next().is_none()
}

fn valid_userio_agent_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
}

fn validate_userio_endpoint(value: &str) -> io::Result<()> {
    let url = reqwest::Url::parse(value).map_err(|_| invalid_browser_binding())?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if !(url.scheme() == "https" || (url.scheme() == "http" && loopback))
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(invalid_browser_binding());
    }
    Ok(())
}

fn validate_userio_token_file(value: &str) -> io::Result<()> {
    let path = Path::new(value);
    if !path.is_absolute()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir | Component::CurDir))
    {
        return Err(invalid_browser_binding());
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|_| invalid_browser_binding())?;
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let uid = unsafe { geteuid() };
    if !metadata.is_file()
        || metadata.file_type().is_symlink()
        || metadata.uid() != uid
        || metadata.mode() & 0o077 != 0
        || metadata.size() < 8
        || metadata.size() > 8192
    {
        return Err(invalid_browser_binding());
    }
    let raw = std::fs::read_to_string(path).map_err(|_| invalid_browser_binding())?;
    let trimmed = raw.trim();
    let token = if trimmed.starts_with('{') {
        let parsed: serde_json::Value =
            serde_json::from_str(trimmed).map_err(|_| invalid_browser_binding())?;
        parsed
            .get("authorization")
            .and_then(serde_json::Value::as_str)
            .map(|value| value.strip_prefix("Bearer ").unwrap_or(value).to_owned())
            .unwrap_or_default()
    } else {
        trimmed.to_owned()
    };
    if token.is_empty() || token.len() > 8192 || token.chars().any(char::is_whitespace) {
        return Err(invalid_browser_binding());
    }
    Ok(())
}

fn validate_userio_binding(env: &BTreeMap<String, String>) -> io::Result<()> {
    let get = |name: &str| env.get(name).map(String::as_str);
    if get("AHAP_BROWSER_TRANSPORT") != Some("userio") {
        return Err(invalid_browser_binding());
    }
    let endpoint = get("AHAP_USERIO_ENDPOINT").ok_or_else(invalid_browser_binding)?;
    validate_userio_endpoint(endpoint)?;
    let agent = get("AHAP_USERIO_AGENT_ID").ok_or_else(invalid_browser_binding)?;
    if !valid_userio_agent_id(agent) {
        return Err(invalid_browser_binding());
    }
    let instance = get("AHAP_USERIO_INSTANCE_ID").ok_or_else(invalid_browser_binding)?;
    if !valid_browser_instance_id(instance) {
        return Err(invalid_browser_binding());
    }
    if get("AHAP_USERIO_CONNECTION_ID").is_some_and(|id| !valid_userio_agent_id(id))
        || get("AHAP_USERIO_PRINCIPAL_ID").is_some_and(|id| id.is_empty() || id.len() > 256)
    {
        return Err(invalid_browser_binding());
    }
    let browser_scope = get("AHAP_BROWSER_ACCOUNT_SCOPE");
    let userio_scope = get("AHAP_USERIO_ACCOUNT_SCOPE");
    if let Some(scope) = browser_scope
        && !valid_sha256_scope(scope)
    {
        return Err(invalid_browser_binding());
    }
    if let Some(scope) = userio_scope
        && (!valid_sha256_scope(scope) || browser_scope.is_some_and(|other| other != scope))
    {
        return Err(invalid_browser_binding());
    }
    if browser_scope.is_none() && userio_scope.is_none() {
        return Err(invalid_browser_binding());
    }
    let access_token_file = get("AHAP_USERIO_ACCESS_TOKEN_FILE");
    let legacy_token_file = get("AHAP_USERIO_TOKEN_FILE");
    if access_token_file.is_some()
        && legacy_token_file.is_some()
        && access_token_file != legacy_token_file
    {
        return Err(invalid_browser_binding());
    }
    let token_file = access_token_file
        .or(legacy_token_file)
        .ok_or_else(invalid_browser_binding)?;
    validate_userio_token_file(token_file)?;
    let forbidden = [
        "AHAP_BROWSER_PAGE_ID",
        "AHAP_BROWSER_CDP_WS_URL",
        "AHAP_BROWSER_CDP_CONTEXT_ID",
        "AHAP_BROWSER_CDP_TARGET_ID",
        "AHAP_BROWSER_VIBE_TARGET",
        "AHAP_BROWSER_VIBE_SESSION_ID",
        "AHAP_BROWSER_VIBE_RELAY_PORT",
        "AHAP_BROWSER_VIBE_STATE_DIR",
        "AHAP_BROWSER_MCP_URL",
        "AHAP_BROWSER_MCP_PROFILE_FILE",
    ];
    if forbidden.iter().any(|key| env.contains_key(*key)) {
        return Err(invalid_browser_binding());
    }
    Ok(())
}

fn validate_browser_binding(env: &BTreeMap<String, String>) -> io::Result<()> {
    let userio_keys = [
        "AHAP_USERIO_ENDPOINT",
        "AHAP_USERIO_AGENT_ID",
        "AHAP_USERIO_INSTANCE_ID",
        "AHAP_USERIO_ACCOUNT_SCOPE",
        "AHAP_USERIO_ACCESS_TOKEN_FILE",
        "AHAP_USERIO_TOKEN_FILE",
        "AHAP_USERIO_CONNECTION_ID",
        "AHAP_USERIO_PRINCIPAL_ID",
    ];
    if env.get("AHAP_BROWSER_TRANSPORT").map(String::as_str) == Some("userio")
        || userio_keys.iter().any(|key| env.contains_key(*key))
    {
        return validate_userio_binding(env);
    }
    if env.get("AHAP_BROWSER_TRANSPORT").map(String::as_str) == Some("bezbrowser") {
        herder::adapters::browser::validate_native_browser_env(env)
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
        return validate_bezbrowser_binding(env);
    }
    if env.get("AHAP_BROWSER_TRANSPORT").map(String::as_str) == Some("mac-mini") {
        return validate_mac_binding(env);
    }
    validate_vibe_binding(env)
}

fn validate_bezbrowser_binding(env: &BTreeMap<String, String>) -> io::Result<()> {
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, "invalid bezbrowser binding");
    let path = Path::new(env.get("AHAP_BEZBROWSER_CONFIG").ok_or_else(bad)?);
    if !path.is_absolute()
        || path
            .components()
            .any(|component| component == Component::ParentDir)
    {
        return Err(bad());
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|_| bad())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !metadata.is_file()
            || metadata.uid() != unsafe { libc::geteuid() }
            || metadata.mode() & 0o077 != 0
        {
            return Err(bad());
        }
    }
    #[cfg(not(unix))]
    if !metadata.is_file() {
        return Err(bad());
    }
    Ok(())
}

fn validate_mac_binding(env: &BTreeMap<String, String>) -> io::Result<()> {
    let bad = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid Mac Mini browser binding",
        )
    };
    let get = |name: &str| env.get(name).map(String::as_str);
    let ssh = get("AGENT_HERDER_MAC_MINI_SSH_TARGET").ok_or_else(bad)?;
    let script = get("AGENT_HERDER_MAC_MINI_CHROME_GATEWAY_SCRIPT").ok_or_else(bad)?;
    let valid_ssh = |value: &str| {
        let mut parts = value.split('@');
        let user = parts.next().unwrap_or_default();
        let host = parts.next().unwrap_or_default();
        !user.is_empty()
            && !host.is_empty()
            && parts.next().is_none()
            && user
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
            && host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
    };
    let valid_path = |value: &str| {
        value.starts_with('/')
            && !value.contains("..")
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/_.-".contains(&byte))
    };
    if !valid_ssh(ssh) || !valid_path(script) {
        return Err(bad());
    }
    if let Some(url) = get("AGENT_HERDER_MAC_MINI_CHROME_GATEWAY_URL") {
        let parsed = reqwest::Url::parse(url).map_err(|_| bad())?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"))
            || parsed.username() != ""
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(bad());
        }
    }
    Ok(())
}

fn validate_vibe_binding(env: &BTreeMap<String, String>) -> io::Result<()> {
    let bad = || io::Error::new(io::ErrorKind::InvalidInput, "invalid Vibe browser binding");
    let get = |name: &str| env.get(name).map(String::as_str);
    let keys = [
        "AHAP_BROWSER_VIBE_TARGET",
        "AHAP_BROWSER_VIBE_SESSION_ID",
        "AHAP_BROWSER_VIBE_RELAY_PORT",
        "AHAP_BROWSER_VIBE_STATE_DIR",
    ];
    if get("AHAP_BROWSER_TRANSPORT") != Some("vibe") {
        return if keys.iter().any(|key| env.contains_key(*key)) {
            Err(bad())
        } else {
            Ok(())
        };
    }
    let target = get("AHAP_BROWSER_VIBE_TARGET").ok_or_else(bad)?;
    if !matches!(target, "mac-mini" | "server-100") {
        return Err(bad());
    }
    let valid_path = |value: &str| {
        value.starts_with('/')
            && !value.contains("..")
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"/_.-".contains(&byte))
    };
    let valid_ssh = |value: &str| {
        let mut parts = value.split('@');
        let user = parts.next().unwrap_or_default();
        let host = parts.next().unwrap_or_default();
        !user.is_empty()
            && !host.is_empty()
            && parts.next().is_none()
            && user
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
            && host
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
    };
    if target == "mac-mini" {
        if get("AGENT_HERDER_VIBE_SERVER_CLI_PATH").is_some() {
            return Err(bad());
        }
        let ssh = get("AGENT_HERDER_VIBE_MAC_SSH_TARGET").ok_or_else(bad)?;
        let node = get("AGENT_HERDER_VIBE_MAC_NODE_PATH").ok_or_else(bad)?;
        let cli = get("AGENT_HERDER_VIBE_MAC_CLI_PATH").ok_or_else(bad)?;
        if !valid_ssh(ssh) || !valid_path(node) || !valid_path(cli) {
            return Err(bad());
        }
    } else {
        if get("AGENT_HERDER_VIBE_MAC_SSH_TARGET").is_some()
            || get("AGENT_HERDER_VIBE_MAC_NODE_PATH").is_some()
            || get("AGENT_HERDER_VIBE_MAC_CLI_PATH").is_some()
        {
            return Err(bad());
        }
        let cli = get("AGENT_HERDER_VIBE_SERVER_CLI_PATH").ok_or_else(bad)?;
        if !valid_path(cli) {
            return Err(bad());
        }
    }
    let session = get("AHAP_BROWSER_VIBE_SESSION_ID").ok_or_else(bad)?;
    if session.is_empty()
        || session.len() > 128
        || !session.as_bytes()[0].is_ascii_alphanumeric()
        || !session
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.:-".contains(&c))
    {
        return Err(bad());
    }
    let scope = get("AHAP_BROWSER_ACCOUNT_SCOPE").ok_or_else(bad)?;
    if scope.len() != 64
        || !scope
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
    {
        return Err(bad());
    }
    let port = match get("AHAP_BROWSER_VIBE_RELAY_PORT") {
        None => 19888,
        Some(raw) if !raw.is_empty() && raw.bytes().all(|c| c.is_ascii_digit()) => {
            raw.parse::<u16>().map_err(|_| bad())?
        }
        _ => return Err(bad()),
    };
    if !(1024..=65534).contains(&port) {
        return Err(bad());
    }
    match get("AHAP_BROWSER_VIBE_STATE_DIR") {
        Some(state)
            if state.len() > 1
                && state.starts_with('/')
                && state
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"_./-".contains(&c))
                && !state.split('/').any(|part| part == "..") => {}
        None if port == 19888 => (),
        _ => return Err(bad()),
    }
    Ok(())
}

fn codex_kind() -> String {
    "codex".into()
}

#[derive(Clone)]
pub struct OpenedOwner {
    pub authority: ScopedAuthority,
    pub owner: OwnerProfile,
    pub database: PathBuf,
    pub workflow_jobs_path: PathBuf,
    pub gate: PathBuf,
    pub generation: String,
}

impl OpenedOwner {
    pub(super) fn separate_workflow_jobs_path(&self) -> PathBuf {
        herder::application::automation_jobs::JobRegistry::owner_path(
            &herder::workflows::WorkflowApplication::workflow_jobs_path(&self.database),
            &self.owner.principal,
            &self.owner.node,
            &self.owner.instance,
        )
    }
}

/// Reject symlinks and any executable path component writable by another UID.
fn trusted_executable(path: &Path) -> io::Result<()> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let uid = unsafe { geteuid() };
    if !path.is_absolute() || path.canonicalize()? != path {
        return Err(invalid());
    }
    for (index, component) in path.ancestors().enumerate() {
        let m = std::fs::symlink_metadata(component)?;
        // Rootless bwrap maps read-only host bind owners outside the user
        // namespace to overflow uid 65534. They remain trusted here only for
        // the namespace's euid 0; a normal host user never accepts that uid.
        let trusted_owner = m.uid() == uid || m.uid() == 0 || (uid == 0 && m.uid() == 65534);
        if !trusted_owner
            || m.mode() & 0o022 != 0
            || (index == 0 && !m.is_file())
            || (index > 0 && !m.is_dir())
        {
            return Err(invalid());
        }
    }
    Ok(())
}
fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "invalid or untrusted scoped launch profile",
    )
}

/// The profile is a local protected file, not MCP arguments or request metadata.
/// Its authority remains subject to the normal generation and hold rechecks.
pub fn open(path: &Path) -> Result<ScopedAuthority, Box<dyn std::error::Error>> {
    Ok(open_profile(path)?.0)
}

/// Explicit opt-in only; an ordinary scoped profile never establishes caller identity.
pub fn open_owner(path: &Path) -> Result<OpenedOwner, Box<dyn std::error::Error>> {
    open_bound_owner(path, true)
}

pub fn open_http_owner(path: &Path) -> Result<OpenedOwner, Box<dyn std::error::Error>> {
    open_bound_owner(path, false)
}

fn open_bound_owner(path: &Path, stdio: bool) -> Result<OpenedOwner, Box<dyn std::error::Error>> {
    let (authority, profile) = open_profile(path)?;
    let mut owner = profile.owner.ok_or_else(invalid)?;
    // Local Codex supplies this process-scoped identity to its stdio children.
    // A shared server uses an explicit trusted profile instead.
    if stdio
        && owner.caller_session.is_none()
        && let Some(id) = std::env::var("CODEX_THREAD_ID").ok().filter(|s| {
            s.len() == 36
                && s.bytes().enumerate().all(|(i, b)| {
                    if matches!(i, 8 | 13 | 18 | 23) {
                        b == b'-'
                    } else {
                        b.is_ascii_hexdigit()
                    }
                })
        })
    {
        owner.caller_session = Some(herder::mcp::catalog::DeliveryPeer {
            host_id: owner.node.clone(),
            harness: "codex".into(),
            native_session_id: id,
        });
    }
    if owner
        .callback_message_prefix
        .as_ref()
        .is_some_and(|prefix| prefix.chars().count() > 64 || prefix.chars().any(char::is_control))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "callback_message_prefix accepts at most 64 characters without control characters",
        )
        .into());
    }
    if [&owner.principal, &owner.node, &owner.instance]
        .iter()
        .any(|s| s.is_empty() || s.len() > 4096 || s.chars().any(char::is_control))
        || !owner.executable.is_absolute()
        || !owner.code_home.is_absolute()
        || !owner.cwd.is_absolute()
    {
        return Err(invalid().into());
    }
    match owner.kind.as_str() {
        _ if owner.is_extra_harness() => {
            let external = matches!(owner.kind.as_str(), "external" | "external-ahap");
            if owner.ahap_base_url.is_some()
                || (!external && owner.ahap_script.is_some())
                || !owner
                    .ahap_env
                    .iter()
                    .all(|(k, v)| match (owner.kind.as_str(), k.as_str()) {
                        ("fast-agent", "FAST_AGENT_HOME") => Path::new(v).is_absolute(),
                        ("external" | "external-ahap", "AHAP_HARNESS") => !v.is_empty(),
                        _ => false,
                    })
            {
                return Err(invalid().into());
            }
            if external || matches!(owner.kind.as_str(), "acp" | "hermes") {
                trusted_executable(&owner.executable)?;
            }
            if let Some(script) = &owner.ahap_script {
                trusted_executable(script)?;
            }
        }
        "codex"
            if owner.ahap_script.is_none()
                && owner.ahap_base_url.is_none()
                && owner.ahap_env.is_empty() => {}
        "chatgpt" | "zai" if owner.ahap_script.is_none() => validate_native_browser(&owner)?,
        "opencode" if owner.ahap_script.is_none() && owner.ahap_base_url.is_some() => {
            trusted_executable(&owner.executable)?;
            let url = reqwest::Url::parse(owner.ahap_base_url.as_deref().ok_or_else(invalid)?)?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host_str().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.query().is_some()
                || url.fragment().is_some()
            {
                return Err(invalid().into());
            }
            for (key, value) in &owner.ahap_env {
                if !allowed_adapter_env(&owner.kind, key)
                    || value.contains('\0')
                    || value.len() > 8192
                {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput,
                        format!("unsupported adapter environment key {key}; use the documented keys for owner.kind, without process loader or identity overrides")).into());
                }
            }
        }
        "opencode" | "codex" | "zcode" | "claude" | "chatgpt" | "zai" => {
            trusted_executable(&owner.executable)?;
            if !owner.ahap_script.as_ref().is_some_and(|p| p.is_absolute()) {
                return Err(invalid().into());
            }
            trusted_executable(owner.ahap_script.as_ref().ok_or_else(invalid)?)?;
            if owner.kind == "opencode" {
                let url = reqwest::Url::parse(owner.ahap_base_url.as_deref().ok_or_else(invalid)?)?;
                if !matches!(url.scheme(), "http" | "https")
                    || url.host_str().is_none()
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.query().is_some()
                    || url.fragment().is_some()
                {
                    return Err(invalid().into());
                }
            } else if owner.ahap_base_url.is_some() {
                return Err(io::Error::new(io::ErrorKind::InvalidInput,
                    "ahap_base_url belongs to opencode; configure the selected adapter through ahap_env").into());
            }
            for (key, value) in &owner.ahap_env {
                if key == "AGENT_HERDER_WORKLOAD_ISOLATION" && value != "off" {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput,
                        "AGENT_HERDER_WORKLOAD_ISOLATION only accepts the exact value \"off\" (direct-child launch without the isolation wrapper)").into());
                }
                if !allowed_adapter_env(&owner.kind, key)
                    || value.contains('\0')
                    || value.len() > 8192
                {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput,
                        format!("unsupported adapter environment key {key}; use the documented keys for owner.kind, without process loader or identity overrides")).into());
                }
            }
            if matches!(owner.kind.as_str(), "chatgpt" | "zai") {
                validate_browser_binding(&owner.ahap_env)?;
            }
        }
        _ => return Err(invalid().into()),
    }
    validate_existing_sessions(&owner)?;
    validate_codex_native_binding(&owner)?;
    if owner.codex_autopilot.as_ref().is_some_and(|pilot| {
        owner.kind != "codex" || !pilot.valid() || !owner.ahap_env.contains_key("AHAP_CODEX_SOCKET")
    }) {
        return Err(invalid().into());
    }
    if owner.codex_recovery.as_ref().is_some_and(|recovery| {
        owner.kind != "codex"
            || !recovery.valid()
            || (owner.ahap_script.is_some() && !owner.ahap_env.contains_key("AHAP_CODEX_BIN"))
            || (recovery.runner == RecoveryRunner::Service
                && (!owner.has_native_codex_binding()
                    || !owner
                        .ahap_env
                        .get("AHAP_CODEX_SOCKET")
                        .is_some_and(|socket| Path::new(socket).is_absolute())))
    }) {
        return Err(invalid().into());
    }
    if owner.opencode_recovery.as_ref().is_some_and(|recovery| {
        owner.kind != "opencode"
            || owner.ahap_script.is_some()
            || owner.ahap_base_url.is_none()
            || !recovery.valid_for("opencode")
    }) {
        return Err(invalid().into());
    }
    if owner.browser_recovery.as_ref().is_some_and(|recovery| {
        !matches!(owner.kind.as_str(), "chatgpt" | "zai")
            || owner.ahap_script.is_some()
            || !recovery.valid_for_browser()
    }) {
        return Err(invalid().into());
    }
    let mut opened = OpenedOwner {
        authority,
        owner,
        workflow_jobs_path: herder::workflows::WorkflowApplication::workflow_jobs_path(
            &profile.database,
        ),
        database: profile.database,
        gate: profile.gate,
        generation: profile.generation,
    };
    let separate = opened.separate_workflow_jobs_path();
    if separate.exists() {
        opened.workflow_jobs_path = separate;
    }
    Ok(opened)
}

/// A protected profile grants only exact existing native identities in its
/// pinned account. No wildcard, native draft alias, or cross-provider import.
fn validate_existing_sessions(owner: &OwnerProfile) -> io::Result<()> {
    if owner.existing_sessions.is_empty() {
        return Ok(());
    }
    if owner.kind != "chatgpt" || owner.existing_sessions.len() > 256 {
        return Err(invalid());
    }
    let scope = owner
        .ahap_env
        .get("AHAP_BROWSER_ACCOUNT_SCOPE")
        .or_else(|| owner.ahap_env.get("AHAP_USERIO_ACCOUNT_SCOPE"))
        .ok_or_else(invalid)?;
    let mut keys = std::collections::BTreeSet::new();
    let mut natives = std::collections::BTreeSet::new();
    for approval in &owner.existing_sessions {
        if !approval.valid()
            || &approval.account_scope != scope
            || !keys.insert(&approval.request_key)
            || !natives.insert(&approval.native_session_id)
        {
            return Err(invalid());
        }
    }
    Ok(())
}

fn open_profile(path: &Path) -> Result<(ScopedAuthority, Profile), Box<dyn std::error::Error>> {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    let uid = unsafe { geteuid() };
    let parent = path.parent().ok_or_else(invalid)?;
    let canonical_parent = parent.canonicalize()?;
    // Root-owned or current-user-owned ancestors must not be replaceable by
    // another user. Same-UID adversaries and concurrent chmod are out of scope.
    for ancestor in canonical_parent.ancestors() {
        let m = std::fs::symlink_metadata(ancestor)?;
        if !m.is_dir() || (m.uid() != uid && m.uid() != 0) || m.mode() & 0o022 != 0 {
            return Err(invalid().into());
        }
    }
    let dir = parent.metadata()?;
    if !path.is_absolute() || !dir.is_dir() || dir.uid() != uid || dir.mode() & 0o077 != 0 {
        return Err(invalid().into());
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != uid
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
        || meta.len() > 16384
    {
        return Err(invalid().into());
    }
    let mut json = String::new();
    (&mut file).take(16385).read_to_string(&mut json)?;
    if json.len() > 16384 {
        return Err(invalid().into());
    }
    let p: Profile = serde_json::from_str(&json)?;
    if p.database.parent() != Some(parent)
        || p.gate.parent() != Some(parent)
        || p.generation.is_empty()
        || p.generation.len() > 4096
        || p.generation.chars().any(char::is_control)
    {
        return Err(invalid().into());
    }
    let gm = std::fs::symlink_metadata(&p.gate)?;
    let _guard = acquire_pinned(&p.gate, gm.dev(), gm.ino())?;
    // O_NOFOLLOW | O_NONBLOCK prevents symlink and special-file blocking.
    let database = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&p.database)?;
    let dm = database.metadata()?;
    let database_parent = p.database.parent().ok_or_else(invalid)?.canonicalize()?;
    if database_parent != canonical_parent
        || !dm.is_file()
        || dm.uid() != uid
        || dm.nlink() != 1
        || dm.mode() & 0o077 != 0
    {
        return Err(invalid().into());
    }
    // Protected ancestors prevent other UIDs from swapping the pathname while
    // SQLite opens it. Pin the file descriptor and compare device/inode again
    // before and after the single read transaction; no same-UID claim is made.
    let db = rusqlite::Connection::open_with_flags(
        &p.database,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )?;
    let same = || -> io::Result<bool> {
        let pinned = database.metadata()?;
        let named = std::fs::symlink_metadata(&p.database)?;
        Ok(pinned.is_file()
            && named.is_file()
            && pinned.dev() == dm.dev()
            && pinned.ino() == dm.ino()
            && named.dev() == dm.dev()
            && named.ino() == dm.ino()
            && named.nlink() == 1
            && named.uid() == uid
            && named.mode() & 0o077 == 0)
    };
    if !same()? {
        return Err(invalid().into());
    }
    db.execute_batch("BEGIN")?;
    let opened_path: String = db.query_row(
        "SELECT file FROM pragma_database_list WHERE name='main'",
        [],
        |r| r.get(0),
    )?;
    let opened_metadata = std::fs::symlink_metadata(&opened_path)?;
    if opened_metadata.dev() != dm.dev() || opened_metadata.ino() != dm.ino() {
        return Err(invalid().into());
    }
    Writer::validate_scoped_schema(&db)?;
    let row: (String, i64, i64, i64, i64) = db.query_row("SELECT generation,gate_device,gate_inode,database_device,database_inode FROM humanstop_authority WHERE singleton=1", [], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?)))?;
    if row
        != (
            p.generation.clone(),
            gm.dev().try_into()?,
            gm.ino().try_into()?,
            dm.dev().try_into()?,
            dm.ino().try_into()?,
        )
        || !same()?
    {
        return Err(invalid().into());
    }
    db.execute_batch("COMMIT")?;
    let mut authority =
        ScopedAuthority::new(p.database.clone(), p.gate.clone(), p.generation.clone())
            .map_err(|_| invalid())?;
    if let Some(owner) = &p.owner {
        authority = authority.with_caller_session(owner.caller_session.clone());
    }
    if let Some(owner) = &p.owner
        && ((matches!(owner.kind.as_str(), "chatgpt" | "zai") && owner.ahap_script.is_none())
            || (owner.kind == "codex"
                && owner.fresh_remote_codex_authority
                && owner.ahap_script.is_some()))
    {
        match std::env::var("AGENT_HERDER_MIGRATION_NEW_AUTHORITIES") {
            Ok(raw) => {
                let scopes: Vec<[String; 3]> = serde_json::from_str(&raw)?;
                if scopes.iter().any(|[node, instance, generation]| {
                    node == &owner.node
                        && instance == &owner.instance
                        && generation == &p.generation
                }) {
                    authority = authority.without_required_migration_epoch();
                }
            }
            Err(std::env::VarError::NotPresent) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok((authority, p))
}

#[cfg(test)]
mod enrollment_tests {
    use super::*;
    use herder::application::scoped_stop::enroll::ExistingSessionApproval;
    fn owner() -> OwnerProfile {
        OwnerProfile {
            request_limit: default_owner_request_limit(),
            fleet_peers: Vec::new(),
            codex_metadata_inventory: false,
            fresh_remote_codex_authority: false,
            restrict_cwd: false,
            caller_session: None,
            callback_message_prefix: None,
            principal: "owner".into(),
            node: "node".into(),
            instance: "profile".into(),
            executable: "/usr/bin/node".into(),
            code_home: "/home/owner".into(),
            cwd: "/home/owner/project".into(),
            kind: "chatgpt".into(),
            ahap_script: Some("/opt/herder/browser.js".into()),
            ahap_base_url: None,
            ahap_env: BTreeMap::from([("AHAP_BROWSER_ACCOUNT_SCOPE".into(), "b".repeat(64))]),
            existing_sessions: vec![ExistingSessionApproval {
                request_key: "k".into(),
                native_session_id: "native~conversation".into(),
                account_scope: "b".repeat(64),
            }],
            codex_recovery: None,
            codex_autopilot: None,
            opencode_recovery: None,
            browser_recovery: None,
        }
    }
    #[test]
    fn exact_profile_account_scope_is_required() {
        let mut profile = owner();
        assert!(validate_existing_sessions(&profile).is_ok());
        profile.existing_sessions[0].account_scope = "a".repeat(64);
        assert!(validate_existing_sessions(&profile).is_err());
        let mut profile = owner();
        profile.kind = "zai".into();
        assert!(validate_existing_sessions(&profile).is_err());
        let mut profile = owner();
        profile.ahap_script = None;
        assert!(validate_existing_sessions(&profile).is_ok());
    }
    #[test]
    fn duplicate_keys_natives_and_wildcards_are_not_grants() {
        let mut profile = owner();
        profile
            .existing_sessions
            .push(profile.existing_sessions[0].clone());
        assert!(validate_existing_sessions(&profile).is_err());
        profile.existing_sessions[1].request_key = "other".into();
        assert!(validate_existing_sessions(&profile).is_err());
        profile.existing_sessions[1].native_session_id = "other".into();
        assert!(validate_existing_sessions(&profile).is_ok());
        profile.existing_sessions[1].request_key = "k".into();
        assert!(validate_existing_sessions(&profile).is_err());
        let mut profile = owner();
        profile.existing_sessions[0].native_session_id = "*".into();
        assert!(validate_existing_sessions(&profile).is_err());
    }
    #[test]
    fn vibe_route_references_are_browser_only() {
        for key in ["AHAP_BROWSER_MCP_URL", "AHAP_BROWSER_MCP_PROFILE_FILE"] {
            assert!(allowed_adapter_env("chatgpt", key));
            assert!(allowed_adapter_env("zai", key));
            assert!(!allowed_adapter_env("codex", key));
            assert!(!allowed_adapter_env("opencode", key));
            assert!(!allowed_adapter_env("zcode", key));
        }
        assert!(!allowed_adapter_env("chatgpt", "VIBE_REMOTE_URL"));
        assert!(!allowed_adapter_env("chatgpt", "VIBE_EXTENSION_UUID"));
        assert!(!allowed_adapter_env("chatgpt", "NODE_OPTIONS"));
    }

    #[test]
    fn userio_binding_accepts_exact_protected_profile() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };
        let path = std::env::temp_dir().join(format!(
            "herder-userio-token-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, "userio-secret-token").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let mut env = BTreeMap::from([
            ("AHAP_BROWSER_TRANSPORT".into(), "userio".into()),
            (
                "AHAP_USERIO_ENDPOINT".into(),
                "https://userio.example/".into(),
            ),
            ("AHAP_USERIO_AGENT_ID".into(), "browser-owner".into()),
            (
                "AHAP_USERIO_INSTANCE_ID".into(),
                "browser-01234567-89ab-cdef-0123-456789abcdef".into(),
            ),
            ("AHAP_BROWSER_ACCOUNT_SCOPE".into(), "b".repeat(64)),
            (
                "AHAP_USERIO_ACCESS_TOKEN_FILE".into(),
                path.to_string_lossy().into_owned(),
            ),
        ]);
        assert!(validate_userio_binding(&env).is_ok());
        env.insert("AHAP_USERIO_ACCOUNT_SCOPE".into(), "b".repeat(64));
        assert!(validate_userio_binding(&env).is_ok());
        env.insert("AHAP_USERIO_CONNECTION_ID".into(), "work".into());
        env.insert("AHAP_USERIO_PRINCIPAL_ID".into(), "principal-work".into());
        assert!(validate_userio_binding(&env).is_ok());
        for key in ["AHAP_USERIO_CONNECTION_ID", "AHAP_USERIO_PRINCIPAL_ID"] {
            assert!(allowed_adapter_env("chatgpt", key));
            assert!(allowed_adapter_env("zai", key));
            assert!(!allowed_adapter_env("codex", key));
        }
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn bezbrowser_binding_accepts_only_a_private_absolute_config() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };
        let path = std::env::temp_dir().join(format!(
            "herder-bezbrowser-config-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let env = BTreeMap::from([
            ("AHAP_BROWSER_TRANSPORT".into(), "bezbrowser".into()),
            ("AHAP_BROWSER_ACCOUNT_SCOPE".into(), "b".repeat(64)),
            (
                "AHAP_BEZBROWSER_CONFIG".into(),
                path.to_string_lossy().into_owned(),
            ),
        ]);
        assert!(validate_browser_binding(&env).is_ok());
        assert!(allowed_adapter_env("chatgpt", "AHAP_BEZBROWSER_CONFIG"));
        let mut unsafe_env = env.clone();
        unsafe_env.insert("AHAP_BEZBROWSER_CONFIG".into(), "relative.json".into());
        assert!(validate_browser_binding(&unsafe_env).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn userio_binding_rejects_unsafe_transport_and_credentials() {
        use std::{
            fs,
            os::unix::fs::PermissionsExt,
            time::{SystemTime, UNIX_EPOCH},
        };
        let path = std::env::temp_dir().join(format!(
            "herder-userio-token-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, "userio-secret-token").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let base = BTreeMap::from([
            ("AHAP_BROWSER_TRANSPORT".into(), "userio".into()),
            (
                "AHAP_USERIO_ENDPOINT".into(),
                "https://userio.example/".into(),
            ),
            ("AHAP_USERIO_AGENT_ID".into(), "browser-owner".into()),
            (
                "AHAP_USERIO_INSTANCE_ID".into(),
                "browser-01234567-89ab-cdef-0123-456789abcdef".into(),
            ),
            ("AHAP_BROWSER_ACCOUNT_SCOPE".into(), "b".repeat(64)),
            (
                "AHAP_USERIO_ACCESS_TOKEN_FILE".into(),
                path.to_string_lossy().into_owned(),
            ),
        ]);
        for (name, value) in [
            ("AHAP_USERIO_ENDPOINT", "http://userio.example/"),
            ("AHAP_USERIO_ENDPOINT", "https://userio.example/path"),
            ("AHAP_USERIO_ENDPOINT", "https://user:pass@userio.example/"),
            ("AHAP_USERIO_INSTANCE_ID", "browser-invalid"),
            ("AHAP_BROWSER_TRANSPORT", "vibe"),
            ("AHAP_USERIO_CONNECTION_ID", "bad/connection"),
            ("AHAP_USERIO_PRINCIPAL_ID", ""),
        ] {
            let mut env = base.clone();
            env.insert(name.into(), value.into());
            assert!(
                validate_userio_binding(&env).is_err(),
                "invalid {name}={value}"
            );
        }
        let mut env = base.clone();
        env.insert("AHAP_BROWSER_CDP_WS_URL".into(), "wss://foreign".into());
        assert!(
            validate_userio_binding(&env).is_err(),
            "mixed CDP/UserIO binding"
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(
            validate_userio_binding(&base).is_err(),
            "group-readable token"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn legacy_profile_without_enrollment_remains_valid() {
        let mut profile = owner();
        profile.existing_sessions.clear();
        profile.kind = "codex".into();
        assert!(validate_existing_sessions(&profile).is_ok());
    }
}
