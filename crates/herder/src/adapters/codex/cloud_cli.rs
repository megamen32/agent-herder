use std::{ffi::OsString, path::PathBuf};

pub(crate) fn executable(configured: Option<OsString>, home: Option<OsString>) -> OsString {
    configured
        .or_else(|| home.map(|home| PathBuf::from(home).join(".local/bin/codex").into_os_string()))
        .unwrap_or_else(|| "codex".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cloud_executable_resolves_override_home_then_path() {
        for (configured, home, expected) in [
            (Some("/opt/bin/codex"), Some("/example"), "/opt/bin/codex"),
            (None, Some("/example"), "/example/.local/bin/codex"),
            (None, None, "codex"),
        ] {
            assert_eq!(
                executable(configured.map(Into::into), home.map(Into::into)),
                OsString::from(expected),
            );
        }
    }
}
