//! Pure decisions about the GPTAdmin relay link: what it would use, and why it is off.
use super::*;
use sha2::{Digest, Sha256};

/// Why the GPTAdmin relay link is off. The words name the fault and never carry a url, a header
/// value, the pin or the fingerprint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelayOffReason {
    /// `AGENT_HERDER_FLEET_CREDENTIAL_PIN` is not set.
    NoPin,
    /// The mesh config is missing or cannot be read.
    ConfigUnreadable,
    /// The mesh config is not the JSON the relay expects.
    ConfigInvalid,
    /// The gptadmin entry of the mesh config is switched off.
    SwitchedOff,
    /// The gptadmin url is not the tenant url the fleet allows.
    UrlNotAllowed,
    /// The pin is not the fingerprint of the url and its headers.
    FingerprintMismatch,
    /// A configured header is not a header http accepts.
    HeaderInvalid,
    /// No authorization header is configured.
    MissingAuthorization,
    /// The http client of the relay cannot be built.
    ClientUnavailable,
}

impl RelayOffReason {
    /// The words a step error and the startup log may print.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::NoPin => "no credential pin is set",
            Self::ConfigUnreadable => "the mesh config cannot be read",
            Self::ConfigInvalid => "the mesh config is invalid",
            Self::SwitchedOff => "the gptadmin server is switched off",
            Self::UrlNotAllowed => "the gptadmin url is not allowed",
            Self::FingerprintMismatch => "the credential fingerprint does not match the pin",
            Self::HeaderInvalid => "a configured header is invalid",
            Self::MissingAuthorization => "no authorization header is configured",
            Self::ClientUnavailable => "the relay client cannot be built",
        }
    }
}

/// The link as the host carries it: on, or off with the reason why.
#[derive(Clone)]
pub enum RelayLink {
    On(Arc<Relay>),
    Off(RelayOffReason),
}

impl RelayLink {
    /// A link that is off for this reason.
    pub fn off(reason: RelayOffReason) -> Self {
        Self::Off(reason)
    }

    /// The relay, or the error a workflow step reports when the link is off.
    pub fn relay(&self) -> Result<&Relay, String> {
        match self {
            Self::On(relay) => Ok(&**relay),
            Self::Off(reason) => Err(format!(
                "gptadmin relay is unavailable: {}",
                reason.as_str()
            )),
        }
    }
}

/// What the link uses when it is on.
pub(super) struct RelaySettings {
    pub(super) url: Url,
    pub(super) headers: HeaderMap,
}

/// Pure: the settings of the link, or the reason why there are none. The config text and the pin
/// are the only inputs; nothing is read, opened or called here.
pub(super) fn decide(
    text: Option<&str>,
    pin: Option<&str>,
) -> Result<RelaySettings, RelayOffReason> {
    let Some(pin) = pin.filter(|pin| !pin.is_empty()) else {
        return Err(RelayOffReason::NoPin);
    };
    let Some(text) = text else {
        return Err(RelayOffReason::ConfigUnreadable);
    };
    let entry = serde_json::from_str::<Config>(text)
        .map_err(|_| RelayOffReason::ConfigInvalid)?
        .mcp
        .servers
        .gptadmin;
    let url = Url::parse(&entry.url).map_err(|_| RelayOffReason::UrlNotAllowed)?;
    if entry.enabled == Some(false) {
        return Err(RelayOffReason::SwitchedOff);
    }
    if !allowed(&url) {
        return Err(RelayOffReason::UrlNotAllowed);
    }
    let Some(fingerprint) = fingerprint_of(&url, &entry.headers) else {
        return Err(RelayOffReason::ConfigInvalid);
    };
    if fingerprint != pin {
        return Err(RelayOffReason::FingerprintMismatch);
    }
    let Some(headers) = header_map(entry.headers) else {
        return Err(RelayOffReason::HeaderInvalid);
    };
    if !headers.contains_key(reqwest::header::AUTHORIZATION) {
        return Err(RelayOffReason::MissingAuthorization);
    }
    Ok(RelaySettings { url, headers })
}

/// Pure: the url the fleet allows: https on the tenant host, without credentials, query or fragment.
fn allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url
            .host_str()
            .is_some_and(|host| host.ends_with(".gptadmin.bezrabotnyi.com"))
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
}

/// Pure: the pin of a url and its headers. The pin hashes the exact JSON the config produces.
fn fingerprint_of(url: &Url, headers: &Headers) -> Option<String> {
    let payload = serde_json::to_vec(&(url.as_str(), headers)).ok()?;
    Some(
        Sha256::digest(payload)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

/// Pure: the header map of the config. The values stay sensitive and are never printed.
fn header_map(headers: Headers) -> Option<HeaderMap> {
    let mut map = HeaderMap::new();
    for (key, value) in headers.0 {
        if value.len() > 8192 {
            return None;
        }
        let key = HeaderName::try_from(key).ok()?;
        let mut value = HeaderValue::try_from(value).ok()?;
        value.set_sensitive(true);
        map.insert(key, value);
    }
    Some(map)
}

#[derive(serde::Deserialize)]
struct Config {
    mcp: Mcp,
}

#[derive(serde::Deserialize)]
struct Mcp {
    servers: Servers,
}

#[derive(serde::Deserialize)]
struct Servers {
    gptadmin: Entry,
}

#[derive(serde::Deserialize)]
struct Entry {
    url: String,
    headers: Headers,
    enabled: Option<bool>,
}
