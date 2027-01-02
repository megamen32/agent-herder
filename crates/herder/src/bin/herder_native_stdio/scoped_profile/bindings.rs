use super::{adapter, trust::trusted_executable, types::OwnerProfile};
use std::{
    collections::BTreeMap,
    io,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
};

/// Only adapter configuration crosses the process boundary. Process loader,
/// identity and HOME variables are set by the composition, never this map.
pub(super) fn allowed_adapter_env(kind: &str, name: &str) -> bool {
    match adapter(kind) {
        p if p.http_binding => matches!(
            name,
            "AHAP_OPENCODE_PASSWORD" | "AHAP_OPENCODE_MODEL" | "OPENCODE_SERVER_USERNAME"
        ),
        p if p.thread_binding => matches!(
            name,
            "AHAP_CODEX_SOCKET"
                | "AHAP_CODEX_BIN"
                | "AHAP_CODEX_CWD"
                | "AHAP_CODEX_MODEL"
                | "CODEX_HOME"
                | "OPENCODEX_API_AUTH_TOKEN"
                | "AGENT_HERDER_WORKLOAD_ISOLATION"
        ),
        p if p.native_queue => matches!(
            name,
            "AHAP_ZCODE_SERVER_NODE"
                | "AHAP_ZCODE_SERVER_ENTRY"
                | "AHAP_ZCODE_CWD"
                | "AHAP_ZCODE_TRANSPORT"
                | "AHAP_ZCODE_CREATE_MODEL"
        ),
        p if !p.runner_paths.is_empty() => p.runner_paths.contains(&name),
        p if p.native_runner => matches!(
            name,
            "ENABLE_CLAUDE_SDK"
                | "HERDER_CLAUDE_WEB_CONFIG_DIR"
                | "HERDER_CLAUDE_WEB_CONFIG_DIRS"
                | "HERDER_CLAUDE_WEB_ROUTINES"
                | "CLAUDE_CONFIG_DIR"
                | "CLAUDE_BIN"
                | "CLAUDE_WORKER_PERMISSION_MODE"
                | "CLAUDE_CWD"
        ),
        p if p.browser => {
            herder::adapters::browser::is_owner_env(name)
                || matches!(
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
                )
        }
        _ => generic_adapter_env(name),
    }
}

// Only this reserved adapter-private namespace crosses to a generic runner.
fn generic_adapter_env(name: &str) -> bool {
    name.strip_prefix("AHAP_ADAPTER_").is_some_and(|suffix| {
        !suffix.is_empty()
            && suffix.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    })
}

#[test]
fn generic_env_does_not_override_runner_identity_or_loader() {
    for (name, allowed) in [
        ("AHAP_ADAPTER_ENDPOINT", true), ("AHAP_ADAPTER_", false),
        ("AHAP_ADAPTER_bad", false), ("AHAP_ADAPTER_X=Y", false),
        ("AHAP_HARNESS", false), ("LD_PRELOAD", false), ("HOME", false),
    ] {
        assert_eq!(allowed_adapter_env("new-adapter", name), allowed, "{name}");
    }
}

/// Validate the fixed installed Vibe child binding before an AHAP process is
/// started. No command, loader override, implicit session or transport fallback
/// is accepted through the profile.
pub(super) fn invalid_browser_binding() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "invalid browser binding")
}

pub(super) fn validate_codex_native_binding(owner: &OwnerProfile) -> io::Result<()> {
    let has_binding = ["AHAP_CODEX_BIN", "CODEX_HOME", "AHAP_CODEX_CWD"]
        .iter()
        .any(|name| owner.ahap_env.contains_key(*name));
    if !super::launch_decide::codex_native_binding_configured(
        adapter(&owner.kind).thread_binding,
        owner.ahap_script.is_some(),
        has_binding,
    ) {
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

pub(super) fn valid_sha256_scope(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn validate_native_browser(owner: &OwnerProfile) -> io::Result<()> {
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
    herder::adapters::browser::validate_native_browser_provider_env(&owner.kind, &owner.ahap_env)
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))
}

pub(super) fn valid_browser_instance_id(value: &str) -> bool {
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

pub(super) fn valid_userio_agent_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.:-".contains(&byte))
}

pub(super) fn validate_userio_endpoint(value: &str) -> io::Result<()> {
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

pub(super) fn validate_userio_token_file(value: &str) -> io::Result<()> {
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

pub(super) fn validate_userio_binding(env: &BTreeMap<String, String>) -> io::Result<()> {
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

pub(super) fn validate_browser_binding(env: &BTreeMap<String, String>) -> io::Result<()> {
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

pub(super) fn validate_bezbrowser_binding(env: &BTreeMap<String, String>) -> io::Result<()> {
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

pub(super) fn validate_mac_binding(env: &BTreeMap<String, String>) -> io::Result<()> {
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

pub(super) fn validate_vibe_binding(env: &BTreeMap<String, String>) -> io::Result<()> {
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
