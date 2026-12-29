//! Pure admission and binding decisions for scoped-profile launch.
//! Environment, filesystem and SQLite reads remain in launch.rs.
use std::path::Path;

pub(super) fn request_limit(raw: Option<&str>, default: usize, max: usize) -> usize {
    herder::mcp::limits::resolve_limit(raw, default, 1, max)
}

pub(super) fn codex_thread_id<'a>(
    stdio: bool,
    caller_session_present: bool,
    raw: Option<&'a str>,
) -> Option<&'a str> {
    if !stdio || caller_session_present {
        return None;
    }
    raw.filter(|id| {
        id.len() == 36
            && id.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
    })
}

pub(super) fn profile_shape_valid(
    parent: &Path,
    database: &Path,
    gate: &Path,
    generation: &str,
) -> bool {
    database.parent() == Some(parent)
        && gate.parent() == Some(parent)
        && !generation.is_empty()
        && generation.len() <= 4096
        && !generation.chars().any(char::is_control)
}

pub(super) fn database_metadata_valid(
    canonical_parent: &Path,
    database_parent: &Path,
    is_file: bool,
    uid: u32,
    expected_uid: u32,
    nlink: u64,
    mode: u32,
) -> bool {
    database_parent == canonical_parent
        && is_file
        && uid == expected_uid
        && nlink == 1
        && mode & 0o077 == 0
}

pub(super) fn database_identity_valid(
    pinned_is_file: bool,
    named_is_file: bool,
    pinned_device: u64,
    pinned_inode: u64,
    named_device: u64,
    named_inode: u64,
    expected_device: u64,
    expected_inode: u64,
    named_nlink: u64,
    named_uid: u32,
    expected_uid: u32,
    named_mode: u32,
) -> bool {
    pinned_is_file
        && named_is_file
        && pinned_device == expected_device
        && pinned_inode == expected_inode
        && named_device == expected_device
        && named_inode == expected_inode
        && named_nlink == 1
        && named_uid == expected_uid
        && named_mode & 0o077 == 0
}

pub(super) fn opened_database_identity_matches(
    opened_device: u64,
    opened_inode: u64,
    expected_device: u64,
    expected_inode: u64,
) -> bool {
    opened_device == expected_device && opened_inode == expected_inode
}

pub(super) fn authority_row_matches(
    row: &(String, i64, i64, i64, i64),
    generation: &str,
    gate_device: i64,
    gate_inode: i64,
    database_device: i64,
    database_inode: i64,
) -> bool {
    row == &(
        generation.to_owned(),
        gate_device,
        gate_inode,
        database_device,
        database_inode,
    )
}

pub(super) fn migration_exemption_applies(
    browser: bool,
    thread_binding: bool,
    fresh_remote_codex_authority: bool,
    has_script: bool,
) -> bool {
    (browser && !has_script) || (thread_binding && fresh_remote_codex_authority && has_script)
}

pub(super) fn migration_scope_matches(
    scopes: &[[String; 3]],
    node: &str,
    instance: &str,
    generation: &str,
) -> bool {
    scopes
        .iter()
        .any(|[n, i, g]| n.as_str() == node && i.as_str() == instance && g.as_str() == generation)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_limit_table() {
        for (raw, default, max, expected) in [
            (None, 4, 16, 4),
            (Some(""), 4, 16, 4),
            (Some("garbage"), 4, 16, 4),
            (Some("0"), 4, 16, 4),
            (Some("1"), 4, 16, 1),
            (Some("100"), 4, 16, 16),
            (Some("7"), 4, 16, 7),
            (Some("-1"), 4, 16, 4),
        ] {
            assert_eq!(request_limit(raw, default, max), expected, "{raw:?}");
        }
    }

    #[test]
    fn codex_thread_id_table() {
        let valid = "01234567-89ab-cdef-0123-456789abcdef";
        for (stdio, existing, raw, expected) in [
            (true, false, Some(valid), Some(valid)),
            (false, false, Some(valid), None),
            (true, true, Some(valid), None),
            (true, false, None, None),
            (true, false, Some(""), None),
            (
                true,
                false,
                Some("0123456789abcdef0123456789abcdef0123"),
                None,
            ),
            (
                true,
                false,
                Some("01234567_89ab-cdef-0123-456789abcdef"),
                None,
            ),
            (
                true,
                false,
                Some("01234567-89ab-cdef-0123-456789abcdeg"),
                None,
            ),
            (
                true,
                false,
                Some("01234567-89AB-CDEF-0123-456789ABCDEF"),
                Some("01234567-89AB-CDEF-0123-456789ABCDEF"),
            ),
        ] {
            assert_eq!(codex_thread_id(stdio, existing, raw), expected);
        }
    }

    #[test]
    fn profile_shape_table() {
        let parent = Path::new("/profiles");
        let too_long = "x".repeat(4097);
        for (db, gate, generation, expected) in [
            ("/profiles/state.db", "/profiles/gate", "g1", true),
            ("/other/state.db", "/profiles/gate", "g1", false),
            ("/profiles/state.db", "/other/gate", "g1", false),
            ("/profiles/state.db", "/profiles/gate", "", false),
            (
                "/profiles/state.db",
                "/profiles/gate",
                too_long.as_str(),
                false,
            ),
            ("/profiles/state.db", "/profiles/gate", "bad\nvalue", false),
        ] {
            assert_eq!(
                profile_shape_valid(parent, Path::new(db), Path::new(gate), generation),
                expected,
                "{db} {gate} {generation:?}"
            );
        }
    }

    #[test]
    fn database_metadata_table() {
        for (parent, file, uid, expected_uid, links, mode, expected) in [
            ("/profiles", true, 1000, 1000, 1, 0o600, true),
            ("/other", true, 1000, 1000, 1, 0o600, false),
            ("/profiles", false, 1000, 1000, 1, 0o600, false),
            ("/profiles", true, 1001, 1000, 1, 0o600, false),
            ("/profiles", true, 1000, 1000, 2, 0o600, false),
            ("/profiles", true, 1000, 1000, 1, 0o640, false),
            ("/profiles", true, 1000, 1000, 1, 0o700, true),
        ] {
            assert_eq!(
                database_metadata_valid(
                    Path::new("/profiles"),
                    Path::new(parent),
                    file,
                    uid,
                    expected_uid,
                    links,
                    mode
                ),
                expected
            );
        }
    }

    #[test]
    fn database_identity_table() {
        let base = (true, true, 1, 2, 1, 2, 1, 2, 1, 1000, 1000, 0o600);
        assert!(database_identity_valid(
            base.0, base.1, base.2, base.3, base.4, base.5, base.6, base.7, base.8, base.9,
            base.10, base.11
        ));
        let cases = [
            (false, true, 1, 2, 1, 2, 1, 2, 1, 1000, 1000, 0o600),
            (true, false, 1, 2, 1, 2, 1, 2, 1, 1000, 1000, 0o600),
            (true, true, 9, 2, 1, 2, 1, 2, 1, 1000, 1000, 0o600),
            (true, true, 1, 9, 1, 2, 1, 2, 1, 1000, 1000, 0o600),
            (true, true, 1, 2, 9, 2, 1, 2, 1, 1000, 1000, 0o600),
            (true, true, 1, 2, 1, 9, 1, 2, 1, 1000, 1000, 0o600),
            (true, true, 1, 2, 1, 2, 1, 2, 2, 1000, 1000, 0o600),
            (true, true, 1, 2, 1, 2, 1, 2, 1, 1001, 1000, 0o600),
            (true, true, 1, 2, 1, 2, 1, 2, 1, 1000, 1000, 0o640),
        ];
        for (index, c) in cases.into_iter().enumerate() {
            assert!(
                !database_identity_valid(
                    c.0, c.1, c.2, c.3, c.4, c.5, c.6, c.7, c.8, c.9, c.10, c.11
                ),
                "case {index}"
            );
        }
    }

    #[test]
    fn opened_database_identity_table() {
        for (device, inode, expected_device, expected_inode, expected) in [
            (1, 2, 1, 2, true),
            (9, 2, 1, 2, false),
            (1, 9, 1, 2, false),
            (0, 0, 0, 0, true),
        ] {
            assert_eq!(
                opened_database_identity_matches(device, inode, expected_device, expected_inode),
                expected
            );
        }
    }

    #[test]
    fn authority_row_table() {
        let row = ("g1".to_owned(), 1, 2, 3, 4);
        for (candidate, expected) in [
            (("g1".to_owned(), 1, 2, 3, 4), true),
            (("g2".to_owned(), 1, 2, 3, 4), false),
            (("g1".to_owned(), 9, 2, 3, 4), false),
            (("g1".to_owned(), 1, 9, 3, 4), false),
            (("g1".to_owned(), 1, 2, 9, 4), false),
            (("g1".to_owned(), 1, 2, 3, 9), false),
        ] {
            assert_eq!(
                authority_row_matches(&candidate, &row.0, row.1, row.2, row.3, row.4),
                expected
            );
        }
    }

    #[test]
    fn migration_exemption_table() {
        for (browser, thread, fresh, script, expected) in [
            (true, false, false, false, true),
            (true, false, false, true, false),
            (false, true, true, true, true),
            (false, true, false, true, false),
            (false, true, true, false, false),
            (false, false, true, true, false),
            (true, true, true, true, true),
            (false, false, false, false, false),
        ] {
            assert_eq!(
                migration_exemption_applies(browser, thread, fresh, script),
                expected
            );
        }
    }

    #[test]
    fn migration_scope_table() {
        let scopes = vec![
            ["node".into(), "instance".into(), "g1".into()],
            ["other".into(), "instance".into(), "g2".into()],
        ];
        for (node, instance, generation, expected) in [
            ("node", "instance", "g1", true),
            ("other", "instance", "g2", true),
            ("node", "instance", "g2", false),
            ("node", "other", "g1", false),
            ("other", "other", "g2", false),
            ("", "instance", "g1", false),
        ] {
            assert_eq!(
                migration_scope_matches(&scopes, node, instance, generation),
                expected
            );
        }
        assert!(!migration_scope_matches(&[], "node", "instance", "g1"));
    }
}
