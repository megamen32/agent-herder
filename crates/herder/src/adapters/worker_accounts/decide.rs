//! Pure decisions used by worker account synchronization.

use std::io;

pub(super) fn needs_sync(pin: Option<&serde_json::Value>, marker_exists: bool) -> bool {
    pin.is_some() || marker_exists
}

pub(super) fn valid_provider_account(alias: &str, provider: &str, prefix: &str) -> bool {
    [alias, provider, prefix].iter().all(|s| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    })
}

pub(super) fn local_error_reason(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::PermissionDenied => "нет доступа",
        io::ErrorKind::Other | io::ErrorKind::InvalidData => "проверьте формат JSONC",
        _ => "ошибка чтения или записи",
    }
}

pub(super) fn exclude_error_reason(kind: io::ErrorKind) -> &'static str {
    match kind {
        io::ErrorKind::PermissionDenied => "нет доступа к исключениям Git",
        _ => "не удалось обновить исключения Git",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn needs_sync_table() {
        let pin = serde_json::Value::Null;
        for (has_pin, marker, expected) in [
            (false, false, false),
            (false, true, true),
            (true, false, true),
            (true, true, true),
        ] {
            assert_eq!(
                needs_sync(has_pin.then_some(&pin), marker),
                expected,
                "{has_pin} {marker}"
            );
        }
    }

    #[test]
    fn provider_account_validation_table() {
        for (alias, provider, prefix, expected) in [
            ("account", "openai", "prefix", true),
            ("a-1", "p_2", "prefix.v3", true),
            ("", "openai", "prefix", false),
            ("account", "", "prefix", false),
            ("account", "openai", "", false),
            ("bad alias", "openai", "prefix", false),
            ("account", "bad/provider", "prefix", false),
            ("account", "openai", "bad prefix", false),
            ("аккаунт", "openai", "prefix", false),
        ] {
            assert_eq!(
                valid_provider_account(alias, provider, prefix),
                expected,
                "{alias:?} {provider:?} {prefix:?}"
            );
        }
    }

    #[test]
    fn local_error_reason_table() {
        for (kind, expected) in [
            (io::ErrorKind::PermissionDenied, "нет доступа"),
            (io::ErrorKind::Other, "проверьте формат JSONC"),
            (io::ErrorKind::InvalidData, "проверьте формат JSONC"),
            (io::ErrorKind::NotFound, "ошибка чтения или записи"),
            (io::ErrorKind::AlreadyExists, "ошибка чтения или записи"),
        ] {
            assert_eq!(local_error_reason(kind), expected);
        }
    }

    #[test]
    fn exclude_error_reason_table() {
        for (kind, expected) in [
            (
                io::ErrorKind::PermissionDenied,
                "нет доступа к исключениям Git",
            ),
            (
                io::ErrorKind::NotFound,
                "не удалось обновить исключения Git",
            ),
            (io::ErrorKind::Other, "не удалось обновить исключения Git"),
        ] {
            assert_eq!(exclude_error_reason(kind), expected);
        }
    }
}
