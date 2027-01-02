//! Native browser harnesses. AHAP owns framing, Herder owns durable delivery,
//! and each site owns its authenticated page operations.
#[cfg(unix)]
mod drafts;
pub(crate) mod draft_route;
mod extension;
mod extensions;
mod refusal;
pub use refusal::Refusal;
#[cfg(unix)]
pub(in crate::adapters::browser) mod dead_targets;
#[cfg(unix)]
mod blank_tabs;
pub(in crate::adapters::browser) mod idle_tabs;
#[cfg(unix)]
mod tab_capacity;
mod tab_spare;
mod tab_choice;
#[cfg(unix)]
#[path = "drafts/tab_memory.rs"]
mod tab_memory;
#[cfg(unix)]
mod tab_open;
pub mod tab_pins;
#[cfg(unix)]
mod tab_room;
pub(crate) mod page;
#[cfg(unix)]
mod message_values;
#[cfg(unix)]
mod port;
#[cfg(unix)]
pub(crate) mod cause;
mod protocol;
#[cfg(unix)]
mod ring_turn;
#[cfg(unix)]
mod seen_chats;
#[cfg(unix)]
mod sessions;
pub(crate) use sessions::Producer;
#[cfg(test)]
pub(crate) mod schema_check;
#[cfg(unix)]
mod stream_rows;

use crate::adapters::cdp::CdpTargetIdentity;
pub use crate::domain::attachment::{
    AttachmentMetadata as BrowserFile, InlineAttachment as BrowserAttachment, MAX_ATTACHMENT_BYTES,
    validate_attachments,
};
use std::{collections::BTreeMap, ffi::OsString, path::PathBuf, sync::Arc};

pub const BROWSER_RPC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// After a possibly accepted click only a provider receipt can settle delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserSubmitError {
    BeforeSend,
    Refused(Refusal),
    Unknown,
}

/// The failed response and its user input on the current conversation branch.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct RecoveryInput {
    pub turn_id: String,
    pub input_item_id: String,
}

impl RecoveryInput {
    fn valid(&self) -> bool {
        valid_label(&self.turn_id)
            && valid_label(&self.input_item_id)
            && self.turn_id != self.input_item_id
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BrowserActivity {
    Idle,
    Busy,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    ChatGpt,
    DeepSeek,
    Zai,
}

impl Provider {
    pub(crate) fn workflow_declarations(self) -> serde_json::Value {
        use serde_json::json;
        match self {
            Self::ChatGpt => json!({"singleTurn":true,"idleSessionCosts":true,"oneContinueInARow":true,
                "sendDiagnostics":true,"foreignDraftWarnings":true,"genUiHandoff":true,
                "extensions":{"mcp":{"scopes":["global"],"transports":["http"],"actions":["list","add","remove","enable"],"enableByDisplayName":true}}}),
            Self::Zai => json!({"preclickDiagnostics":true}),
            Self::DeepSeek => json!({}),
        }
    }

    /// Controls advertised in this adapter's initialize manifest.
    pub fn control_capabilities(self) -> serde_json::Value {
        let mut controls = serde_json::json!({"cancelTurn":true,"permissionReply":false,"steer":false});
        if matches!(self, Self::ChatGpt | Self::Zai) {
            controls["pollHistory"] = serde_json::json!(true);
            controls["autopilot"] = serde_json::json!(true);
        }
        if self == Self::ChatGpt {
            controls["composerGoal"] = serde_json::json!(true);
            controls["attachmentCaptionRequired"] = serde_json::json!(false);
            controls["sessionAttachmentDeliveryV1"] = serde_json::json!(true);
        } else if self == Self::Zai && self.supports_attachments() {
            controls["imageInput"] = serde_json::json!(true);
            controls["fileInput"] = serde_json::json!(true);
        }
        controls
    }

    /// The longest message of the site, in UTF-16 units. Measured for ChatGPT only.
    fn message_units(self) -> usize {
        match self {
            Self::ChatGpt => crate::domain::attachment::BROWSER_MESSAGE_UNITS,
            Self::DeepSeek | Self::Zai => crate::domain::attachment::UNMEASURED_MESSAGE_UNITS,
        }
    }
    fn supports_guarded_recovery(self) -> bool {
        // Guarded submit requires a provider implementation that can prove
        // and recheck the failed response and its exact input before clicking.
        match self {
            Self::ChatGpt => true,
            Self::DeepSeek | Self::Zai => false,
        }
    }

    /// The bridge gets an event of the page when a turn is over: the tab's lease is held until then (`page::hold`). The
    /// others are asked, so a hold would only keep their tab until its limit. So it was with a Dot and its tasks, whose
    /// pages report no end: each send kept a tab for 15 minutes, and the next one opened another (live pro100, 26.12.2026).
    fn reports_turn_end(self, chat: &str) -> bool {
        use crate::adapters::chatgpt::{dot_tasks, dots};
        matches!(self, Self::ChatGpt) && !dots::is_session(chat) && !dot_tasks::is_session(chat)
    }

    fn supports_attachments(self) -> bool {
        !matches!(self, Self::DeepSeek)
    }

    fn requires_attachment_caption(self) -> bool {
        matches!(self, Self::Zai)
    }

    fn name(self) -> &'static str {
        match self {
            Self::ChatGpt => "chatgpt",
            Self::DeepSeek => "deepseek",
            Self::Zai => "zai",
        }
    }

    fn origin(self) -> &'static str {
        match self {
            Self::ChatGpt => "https://chatgpt.com",
            Self::DeepSeek => "https://chat.deepseek.com",
            Self::Zai => "https://chat.z.ai",
        }
    }

    /// The page path that shows a remote session (a ChatGPT Dot has its own `/dots/…` page).
    fn route_path(self, remote: &str) -> String {
        match self {
            Self::DeepSeek => format!("/a/chat/s/{remote}"),
            Self::ChatGpt | Self::Zai => crate::adapters::chatgpt::dots::path(remote),
        }
    }
}

#[test]
fn route_paths_name_each_provider_page() {
    let dot = format!("dot_{}_{}", "a".repeat(64), "b".repeat(32));
    for (provider, remote, expected) in [
        (Provider::ChatGpt, "abc-1", "/c/abc-1".to_owned()),
        (Provider::ChatGpt, dot.as_str(), format!("/dots/{}~{}", "a".repeat(64), "b".repeat(32))),
        (Provider::Zai, "abc-1", "/c/abc-1".to_owned()),
        (Provider::DeepSeek, "abc-1", "/a/chat/s/abc-1".to_owned()),
    ] {
        assert_eq!(provider.route_path(remote), expected);
    }
}

/// Owner setting read by the ChatGPT adapter (`chatgpt/native/model.rs`).
pub const CHATGPT_MODEL_ENV: &str = "AGENT_HERDER_CHATGPT_MODEL";

/// Owner settings passed to the browser process. They are not part of the
/// browser binding, so they are never validated with it.
const OWNER_ENV: [&str; 1] = [CHATGPT_MODEL_ENV];

/// Whether a profile may pass this variable to a browser child.
pub fn is_owner_env(name: &str) -> bool {
    OWNER_ENV.contains(&name)
}

/// The browser binding alone: owner settings removed before validation.
fn binding_only(env: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    env.iter()
        .filter(|(k, _)| !OWNER_ENV.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

const NATIVE_ENV: [&str; 9] = [
    "AHAP_BROWSER_TRANSPORT",
    "AHAP_BROWSER_CDP_WS_URL",
    "AHAP_BROWSER_CDP_CONTEXT_ID",
    "AHAP_BROWSER_CDP_TARGET_ID",
    "AHAP_BROWSER_ACCOUNT_SCOPE",
    "AHAP_BROWSER_CDP_ORIGIN_PORT",
    "AHAP_BROWSER_EXTENSION_LISTEN",
    "AHAP_BROWSER_EXTENSION_TOKEN_FILE",
    "AHAP_BEZBROWSER_CONFIG",
];

fn valid_label(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
}

fn valid_route(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The protected owner profile and standalone runner accept the same binding.
pub fn validate_native_browser_env(env: &BTreeMap<String, String>) -> Result<(), &'static str> {
    let get = |name| env.get(name).map(String::as_str);
    if !get("AHAP_BROWSER_ACCOUNT_SCOPE").is_some_and(|s| {
        s.len() == 64
            && s.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }) {
        return Err("invalid native browser account scope");
    }
    if get("AHAP_BROWSER_TRANSPORT") == Some("herder-extension") {
        if env.len() != 4
            || get("AHAP_BROWSER_EXTENSION_LISTEN")
                .and_then(extension::listen_address)
                .is_none()
            || !get("AHAP_BROWSER_EXTENSION_TOKEN_FILE").is_some_and(|s| {
                let path = std::path::Path::new(s);
                path.is_absolute()
                    && !path
                        .components()
                        .any(|part| part == std::path::Component::ParentDir)
            })
        {
            return Err("invalid native Herder extension binding");
        }
        return Ok(());
    }
    if get("AHAP_BROWSER_TRANSPORT") == Some("bezbrowser") {
        if env.len() != 3 || !get("AHAP_BEZBROWSER_CONFIG").is_some_and(valid_config_path) {
            return Err("invalid bezbrowser binding");
        }
        return Ok(());
    }
    if get("AHAP_BROWSER_TRANSPORT") != Some("direct-cdp")
        || env.keys().any(|k| !NATIVE_ENV[..6].contains(&k.as_str()))
        || !get("AHAP_BROWSER_CDP_CONTEXT_ID").is_some_and(valid_label)
        || !get("AHAP_BROWSER_CDP_TARGET_ID").is_some_and(valid_label)
    {
        return Err("invalid native browser context or target binding");
    }
    let ws = get("AHAP_BROWSER_CDP_WS_URL").ok_or("missing browser WebSocket URL")?;
    let url = reqwest::Url::parse(ws).map_err(|_| "invalid browser WebSocket URL")?;
    if url.scheme() != "ws"
        || !matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url
            .path()
            .strip_prefix("/devtools/browser/")
            .is_some_and(valid_route)
    {
        return Err("expected a loopback browser WebSocket endpoint");
    }
    if let Some(port) = get("AHAP_BROWSER_CDP_ORIGIN_PORT")
        && (!port.bytes().all(|b| b.is_ascii_digit()) || !port.parse::<u16>().is_ok_and(|p| p > 0))
    {
        return Err("invalid browser origin port");
    }
    Ok(())
}

/// A provider can retire a transport without weakening the shared binding checks.
pub fn validate_native_browser_provider_env(kind: &str, env: &BTreeMap<String, String>) -> Result<(), &'static str> {
    if kind == "chatgpt" && env.get("AHAP_BROWSER_TRANSPORT").map(String::as_str) == Some("herder-extension") {
        return Err("retired ChatGPT extension transport; use bezbrowser");
    }
    validate_native_browser_env(env)
}

fn valid_config_path(value: &str) -> bool {
    let path = std::path::Path::new(value);
    path.is_absolute()
        && !path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
}

#[derive(Clone)]
struct Config {
    provider: Provider,
    identity: CdpTargetIdentity,
    endpoint: String,
    scope: String,
    origin_port: Option<u16>,
    extension: Option<extension::ExtensionLink>,
    browser_id: Option<String>,
    bezbrowser_namespace: Option<String>,
    bezbrowser_legacy_namespace: Option<String>,
    bezbrowser: Option<Arc<dyn crate::application::browser_chat_parent::BrowserMcp + Send + Sync>>,
    home: PathBuf,
    cwd: PathBuf,
}

impl Config {
    fn has_session_waits(&self) -> bool {
        matches!(self.provider, Provider::DeepSeek)
    }

    fn session_wait(&self, chat: &str) -> Option<serde_json::Value> {
        if !self.has_session_waits() { return None; }
        let mut wait = crate::adapters::deepseek::pause::status(&self.scope, chat)?;
        if wait["readsPaused"] == true {
            // The account challenge may move between tabs during a redraw.
            wait["url"] = serde_json::json!(self.provider.origin());
            wait["hostId"] = serde_json::json!(self.identity.node_id);
        }
        Some(wait)
    }

    fn retry_delay(&self, chat: &str) -> Option<(&'static str, u64)> {
        use crate::adapters::deepseek::{pause, pace};
        let wait = self.session_wait(chat)?;
        (wait["failed"] != true).then(|| pause::delay(&wait, pace::now()))
    }

    async fn load(
        args: impl Iterator<Item = OsString>,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        const USAGE: &str =
            "usage: herder-browser --harness chatgpt|deepseek|zai --node NODE --instance INSTANCE";
        let mut flags = BTreeMap::new();
        let mut args = args.map(|s| s.into_string().map_err(|_| USAGE));
        while let Some(flag) = args.next() {
            let flag = flag?;
            let value = args.next().ok_or(USAGE)??;
            if !matches!(flag.as_str(), "--harness" | "--node" | "--instance")
                || !valid_label(&value)
                || flags.insert(flag, value).is_some()
            {
                return Err(USAGE.into());
            }
        }
        let provider = match flags.get("--harness").map(String::as_str) {
            Some("chatgpt") => Provider::ChatGpt,
            Some("deepseek") => Provider::DeepSeek,
            Some("zai") => Provider::Zai,
            _ => return Err(USAGE.into()),
        };
        let env: BTreeMap<String, String> = NATIVE_ENV
            .iter()
            .chain(OWNER_ENV.iter())
            .filter_map(|&k| std::env::var(k).ok().map(|v| (k.to_owned(), v)))
            .collect();
        validate_native_browser_provider_env(provider.name(), &binding_only(&env))?;
        let (
            extension,
            browser_id,
            bezbrowser_namespace,
            bezbrowser_legacy_namespace,
            bezbrowser,
            browser_context_id,
            target_id,
            endpoint,
        ) = if let Some(listen) = env.get("AHAP_BROWSER_EXTENSION_LISTEN") {
            let address =
                extension::listen_address(listen).ok_or("invalid browser extension listener")?;
            let token_file = std::path::Path::new(&env["AHAP_BROWSER_EXTENSION_TOKEN_FILE"]);
            let link = extension::ExtensionLink::bind(address, token_file, provider.name()).await?;
            (
                Some(link),
                None,
                None,
                None,
                None,
                "herder-extension".into(),
                "extension-anchor".into(),
                format!("extension://{listen}"),
            )
        } else if env.get("AHAP_BROWSER_TRANSPORT").map(String::as_str) == Some("bezbrowser") {
            let path = std::path::Path::new(&env["AHAP_BEZBROWSER_CONFIG"]);
            let binding = crate::application::browser_mcp::load(path)?;
            (
                None,
                Some(binding.browser_id.clone()),
                Some(binding.namespace),
                Some(binding.legacy_namespace),
                Some(binding.mcp),
                binding.browser_id,
                "bezbrowser-anchor".into(),
                provider.origin().into(),
            )
        } else {
            (
                None,
                None,
                None,
                None,
                None,
                env["AHAP_BROWSER_CDP_CONTEXT_ID"].clone(),
                env["AHAP_BROWSER_CDP_TARGET_ID"].clone(),
                env["AHAP_BROWSER_CDP_WS_URL"].clone(),
            )
        };
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .ok_or("missing absolute browser owner home")?;
        Ok(Self {
            provider,
            identity: CdpTargetIdentity {
                node_id: flags.remove("--node").ok_or(USAGE)?,
                instance_id: flags.remove("--instance").ok_or(USAGE)?,
                browser_context_id,
                target_id,
            },
            endpoint,
            scope: env["AHAP_BROWSER_ACCOUNT_SCOPE"].clone(),
            origin_port: env
                .get("AHAP_BROWSER_CDP_ORIGIN_PORT")
                .and_then(|s| s.parse().ok()),
            extension,
            browser_id,
            bezbrowser_namespace,
            bezbrowser_legacy_namespace,
            bezbrowser,
            home,
            cwd: std::env::current_dir().map_err(|_| "browser owner cwd unavailable")?,
        })
    }
}

#[cfg(unix)]
pub async fn run(args: impl Iterator<Item = OsString>) -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::load(args).await?;
    protocol::serve(
        config,
        tokio::io::BufReader::new(tokio::io::stdin()),
        tokio::io::stdout(),
    )
    .await?;
    Ok(())
}

#[cfg(not(unix))]
pub async fn run(_: impl Iterator<Item = OsString>) -> Result<(), Box<dyn std::error::Error>> {
    Err("native browser owner profiles require a Unix draft store".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_only_a_chat_whose_page_reports_the_end_of_a_turn_keeps_its_tab() {
        let dot = format!("dot_{}_{}", "a".repeat(64), "b".repeat(32));
        let task = format!("dottask_{}", "c".repeat(32));
        let chat = "aaaaaaaa-1111-4111-8111-111111111111";
        for (provider, id, expected) in [
            (Provider::ChatGpt, chat, true),
            (Provider::ChatGpt, dot.as_str(), false),
            (Provider::ChatGpt, task.as_str(), false),
            (Provider::DeepSeek, chat, false),
        ] {
            assert_eq!(provider.reports_turn_end(id), expected, "{id}");
        }
    }

    fn bezbrowser_env() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("AHAP_BROWSER_TRANSPORT".into(), "bezbrowser".into()),
            ("AHAP_BROWSER_ACCOUNT_SCOPE".into(), "a".repeat(64)),
            (
                "AHAP_BEZBROWSER_CONFIG".into(),
                "/home/herder/.config/bezbrowser.json".into(),
            ),
        ])
    }

    #[test]
    fn native_provider_transport_keeps_zai_extension_and_chatgpt_bezbrowser() {
        let extension = BTreeMap::from([
            ("AHAP_BROWSER_TRANSPORT".into(), "herder-extension".into()),
            ("AHAP_BROWSER_ACCOUNT_SCOPE".into(), "a".repeat(64)),
            ("AHAP_BROWSER_EXTENSION_LISTEN".into(), "127.0.0.1:12345".into()),
            ("AHAP_BROWSER_EXTENSION_TOKEN_FILE".into(), "/fixture/token".into()),
        ]);
        for (kind, env, accepted) in [("chatgpt", &extension, false), ("zai", &extension, true), ("chatgpt", &bezbrowser_env(), true)] {
            assert_eq!(validate_native_browser_provider_env(kind, env).is_ok(), accepted);
        }
    }

    #[test]
    fn owner_settings_are_passed_but_never_part_of_the_binding() {
        let owner_only = |key: &str| BTreeMap::from([(key.to_owned(), "x".to_owned())]);
        let table = [
            (CHATGPT_MODEL_ENV, true),
            ("AHAP_BROWSER_TRANSPORT", false),
            ("AHAP_BROWSER_CDP_TARGET_ID", false),
        ];
        for (key, owner) in table {
            assert_eq!(is_owner_env(key), owner, "{key}");
            assert_eq!(binding_only(&owner_only(key)).is_empty(), owner, "{key}");
        }
        let mut env = bezbrowser_env();
        env.insert(CHATGPT_MODEL_ENV.into(), "6.3 Astra".into());
        assert!(validate_native_browser_env(&binding_only(&env)).is_ok());
        assert!(validate_native_browser_env(&env).is_err());
    }

    #[test]
    fn bezbrowser_binding_requires_the_exact_scoped_environment() {
        let env = bezbrowser_env();
        assert!(validate_native_browser_env(&env).is_ok());

        let mut missing_scope = env.clone();
        missing_scope.remove("AHAP_BROWSER_ACCOUNT_SCOPE");
        assert!(validate_native_browser_env(&missing_scope).is_err());

        let mut extra_binding = env;
        extra_binding.insert("AHAP_BROWSER_CDP_TARGET_ID".into(), "tab".into());
        assert!(validate_native_browser_env(&extra_binding).is_err());
    }
}
