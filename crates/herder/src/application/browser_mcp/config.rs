use super::stdio::PersistentStdioBrowserMcp;
use crate::application::browser_chat_parent::{
    AnyBrowserMcp, BrowserMcp, ChatRoute, HttpBrowserMcp,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ConfigFile {
    #[serde(default)]
    browser_id: Option<String>,
    #[serde(default)]
    endpoint: Option<String>,
    #[serde(default)]
    token_file: Option<PathBuf>,
    #[serde(default)]
    stdio_command: Option<Vec<String>>,
    #[serde(default = "default_client_id")]
    client_id: String,
    #[serde(default)]
    routes: Option<BTreeMap<String, ChatRoute>>,
}

pub(super) fn default_client_id() -> String {
    "herder-browser".into()
}

pub(crate) struct Binding {
    pub browser_id: String,
    pub namespace: String,
    pub legacy_namespace: String,
    pub mcp: Arc<dyn BrowserMcp + Send + Sync>,
}

pub(crate) fn load(path: &Path) -> Result<Binding, String> {
    trusted_config_file(path)?;
    let raw =
        std::fs::read_to_string(path).map_err(|_| "bezbrowser config is unreadable".to_owned())?;
    let config: ConfigFile =
        serde_json::from_str(&raw).map_err(|_| "bezbrowser config is invalid".to_owned())?;
    let browser_id = configured_browser_id(&config)?;
    if !valid_label(&browser_id) || !valid_label(&config.client_id) {
        return Err("bezbrowser config has an invalid browser or client id".into());
    }
    let namespace = namespace(&browser_id, &config);
    let legacy_namespace = legacy_namespace(&raw);
    let mcp = match (config.stdio_command, config.endpoint, config.token_file) {
        (Some(command), None, None)
            if !command.is_empty() && command.iter().all(|v| valid_label(v)) =>
        {
            Arc::new(PersistentStdioBrowserMcp::new(command, config.client_id))
                as Arc<dyn BrowserMcp + Send + Sync>
        }
        (None, Some(endpoint), Some(token_file))
            if valid_endpoint(&endpoint) && valid_path(&token_file) =>
        {
            Arc::new(AnyBrowserMcp::Http(HttpBrowserMcp {
                endpoint,
                token_file,
                client_id: config.client_id,
            })) as Arc<dyn BrowserMcp + Send + Sync>
        }
        _ => {
            return Err(
                "bezbrowser config needs stdio_command, or endpoint with token_file".into(),
            );
        }
    };
    Ok(Binding {
        browser_id,
        namespace,
        legacy_namespace,
        mcp,
    })
}

pub(super) fn configured_browser_id(config: &ConfigFile) -> Result<String, String> {
    let route_browser_id = config
        .routes
        .as_ref()
        .and_then(|routes| routes.get("*"))
        .map(|route| route.browser_id.as_str());
    match (config.browser_id.as_deref(), route_browser_id) {
        (Some(browser_id), Some(route_browser_id)) if browser_id != route_browser_id => {
            Err("bezbrowser config has conflicting browser ids".into())
        }
        (Some(browser_id), _) | (None, Some(browser_id)) => Ok(browser_id.into()),
        (None, None) => Err("bezbrowser config has no browser id".into()),
    }
}

pub(super) fn namespace(browser_id: &str, config: &ConfigFile) -> String {
    let values = (
        browser_id,
        &config.endpoint,
        &config.token_file,
        &config.stdio_command,
        &config.client_id,
    );
    stable_namespace(
        &serde_json::to_vec(&values).expect("bezbrowser namespace values are serializable"),
    )
}

pub(super) fn legacy_namespace(raw: &str) -> String {
    stable_namespace(raw.as_bytes())
}

pub(super) fn stable_namespace(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(super) fn trusted_config_file(path: &Path) -> Result<(), String> {
    if !path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::CurDir
            )
        })
        || path
            .canonicalize()
            .map_err(|_| "bezbrowser config is untrusted")?
            != path
    {
        return Err("bezbrowser config is untrusted".into());
    }
    let metadata = std::fs::symlink_metadata(path).map_err(|_| "bezbrowser config is untrusted")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let uid = unsafe { libc::geteuid() };
        if !metadata.is_file()
            || metadata.uid() != uid
            || metadata.mode() & 0o077 != 0
            || path
                .ancestors()
                .skip(1)
                .any(|parent| match std::fs::symlink_metadata(parent) {
                    Ok(meta) => {
                        !meta.is_dir()
                            || (meta.uid() != uid && meta.uid() != 0)
                            || meta.mode() & 0o022 != 0
                    }
                    Err(_) => true,
                })
        {
            return Err("bezbrowser config is untrusted".into());
        }
    }
    #[cfg(not(unix))]
    if !metadata.is_file() {
        return Err("bezbrowser config is untrusted".into());
    }
    Ok(())
}

pub(super) fn valid_label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control)
}

pub(super) fn valid_path(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|component| component == std::path::Component::ParentDir)
}

pub(super) fn valid_endpoint(value: &str) -> bool {
    reqwest::Url::parse(value).is_ok_and(|url| {
        (url.scheme() == "https"
            || (url.scheme() == "http"
                && url.host_str().is_some_and(|host| {
                    host.trim_matches(['[', ']'])
                        .parse::<IpAddr>()
                        .is_ok_and(|ip| ip.is_loopback())
                })))
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}
