use super::*;

impl Relay {
    /// Uses the same ZCode binding and generation pin as the existing Fleet Cabinet.
    pub fn configured() -> Option<Self> {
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
        use sha2::{Digest, Sha256};
        use std::{io::Read, path::PathBuf};
        let pin = std::env::var("AGENT_HERDER_FLEET_CREDENTIAL_PIN").ok()?;
        let path = std::env::var_os("AGENT_HERDER_FLEET_MESH_CONFIG")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .map(|home| PathBuf::from(home).join(".zcode/cli/config.json"))
            })?;
        let mut bytes = Vec::new();
        std::fs::File::open(path)
            .ok()?
            .take(262145)
            .read_to_end(&mut bytes)
            .ok()?;
        if bytes.len() > 262144 {
            return None;
        }
        let entry = serde_json::from_slice::<Config>(&bytes)
            .ok()?
            .mcp
            .servers
            .gptadmin;
        let url = Url::parse(&entry.url).ok()?;
        if entry.enabled == Some(false)
            || url.scheme() != "https"
            || !url.host_str()?.ends_with(".gptadmin.bezrabotnyi.com")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let generation = Sha256::digest(serde_json::to_vec(&(url.as_str(), &entry.headers)).ok()?)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        if generation != pin {
            return None;
        }
        let mut headers = HeaderMap::new();
        for (key, value) in entry.headers.0 {
            if value.len() > 8192 {
                return None;
            }
            let key = reqwest::header::HeaderName::try_from(key).ok()?;
            let mut value = HeaderValue::try_from(value).ok()?;
            value.set_sensitive(true);
            headers.insert(key, value);
        }
        if !headers.contains_key(reqwest::header::AUTHORIZATION) {
            return None;
        }
        Self::new(url, headers).ok()
    }
}
