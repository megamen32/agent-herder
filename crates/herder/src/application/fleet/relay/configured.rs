use super::*;

impl Relay {
    /// The GPTAdmin link: on, or off with the reason why. The pin and the mesh config are read
    /// here; the decision itself is the pure `link::decide`.
    pub fn link() -> RelayLink {
        let link = Relay::build_link();
        if let RelayLink::Off(reason) = &link {
            crate::qlog!("gptadmin relay is unavailable: {}", reason.as_str());
        }
        link
    }

    fn build_link() -> RelayLink {
        let pin = std::env::var("AGENT_HERDER_FLEET_CREDENTIAL_PIN").ok();
        match super::link::decide(mesh_config().as_deref(), pin.as_deref()) {
            Ok(settings) => match Relay::new(settings.url, settings.headers) {
                Ok(relay) => RelayLink::On(Arc::new(relay)),
                Err(_) => RelayLink::Off(RelayOffReason::ClientUnavailable),
            },
            Err(reason) => RelayLink::Off(reason),
        }
    }
}

/// The text of the mesh config, or nothing when it cannot be read.
fn mesh_config() -> Option<String> {
    use std::{io::Read, path::PathBuf};
    let path = std::env::var_os("AGENT_HERDER_FLEET_MESH_CONFIG")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".zcode/cli/config.json"))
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
    String::from_utf8(bytes).ok()
}
