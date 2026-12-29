//! Whether channel-backed workflow effects are unavailable on this platform.
#[cfg(any(not(unix), test))]
fn required(explicit: bool, default_exists: std::io::Result<bool>) -> bool {
    explicit || !matches!(default_exists, Ok(false))
}

#[cfg(not(unix))]
pub(super) fn unavailable_reason() -> Option<&'static str> {
    let explicit = std::env::var_os("AGENT_HERDER_CHANNEL_DIR").is_some();
    let may_exist = if explicit {
        Ok(false) // explicit configuration is sufficient; do not probe it
    } else {
        std::env::home_dir()
            .map(|home| home.join(".local/state/agent-herder/channels").try_exists())
            .unwrap_or(Ok(false))
    };
    required(explicit, may_exist)
        .then_some("protected coordination channel store is unavailable on this platform")
}

#[cfg(unix)]
pub(super) fn unavailable_reason() -> Option<&'static str> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configured_or_unobservable_store_is_not_empty() {
        assert!(!required(false, Ok(false)));
        assert!(required(true, Ok(false)));
        assert!(required(false, Ok(true)));
        assert!(required(false, Err(std::io::ErrorKind::PermissionDenied.into())));
    }
}
