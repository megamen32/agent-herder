use super::*;

pub const CONFIG_ENV: &str = "HERDER_BROWSER_CHAT_CONFIG";
pub(super) const WILDCARD: &str = "*";
pub(super) static WILDCARD_WARNING_EMITTED: AtomicBool = AtomicBool::new(false);
pub(super) const CLAIM_TTL_MS: u64 = 5 * 60 * 1_000;
pub(super) const CALL_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const SENT_POLLS: usize = 10;
pub(super) const SENT_POLL_INTERVAL: Duration = Duration::from_millis(300);
/// CDP modifier bit for Shift: Shift+Enter starts a new paragraph instead of
/// sending.
pub(super) const SHIFT: u8 = 8;

// ---------------------------------------------------------------- data

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChatRoute {
    /// Enable automatic session discovery for this named project route.
    #[serde(default)]
    pub project: bool,
    pub browser_id: String,
    pub url_prefix: String,
    #[serde(default)]
    pub composer: ComposerTarget,
    #[serde(default)]
    pub composer_label: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComposerTarget {
    #[default]
    Project,
    Thread,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserChatConfig {
    #[serde(default)]
    pub endpoint: Option<String>,
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    #[serde(default)]
    pub stdio_command: Option<Vec<String>>,
    #[serde(default = "default_client_id")]
    pub client_id: String,
    /// Where Herder remembers its own tab per route. Defaults to the config
    /// path with `.tabs.json` appended.
    #[serde(default)]
    pub tab_state_file: Option<PathBuf>,
    pub routes: BTreeMap<String, ChatRoute>,
}

pub(super) fn default_client_id() -> String {
    "herder-callback".into()
}

/// The browser tab a delivery works in, with the lease that fences it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    pub browser_id: String,
    pub tab_id: u64,
    pub lease_id: String,
}

/// One input action against the leased tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Keystroke {
    Type(String),
    NewLine,
    Send,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Composer {
    Missing,
    Empty,
    /// The owner's unsent draft, kept verbatim so it can be put back.
    Busy(String),
}

/// What a delivery does with the composer it found in Herder's own tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    Send,
    /// Lift the owner's draft out, send, then type the draft back.
    PreserveDraft(String),
    Fail(&'static str),
}
