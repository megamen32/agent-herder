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
        base.0, base.1, base.2, base.3, base.4, base.5, base.6, base.7, base.8, base.9, base.10,
        base.11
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
            !database_identity_valid(c.0, c.1, c.2, c.3, c.4, c.5, c.6, c.7, c.8, c.9, c.10, c.11),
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

#[test]
fn callback_prefix_table() {
    let long = "x".repeat(65);
    for (value, expected) in [
        (None, true),
        (Some(""), true),
        (Some("prefix"), true),
        (Some("x\n"), false),
        (Some("x\t"), false),
        (Some(long.as_str()), false),
    ] {
        assert_eq!(callback_prefix_valid(value), expected);
    }
}

#[test]
fn owner_identity_table() {
    let too_long = "x".repeat(4097);
    for (backend, principal, node, instance, exe, home, cwd, expected) in [
        (true, "p", "n", "i", true, true, true, true),
        (false, "p", "n", "i", true, true, true, false),
        (true, "", "n", "i", true, true, true, false),
        (true, "p", "", "i", true, true, true, false),
        (true, "p", "n", "i\n", true, true, true, false),
        (true, "p", "n", "i", false, true, true, false),
        (true, "p", "n", "i", true, false, true, false),
        (true, "p", "n", "i", true, true, false, false),
        (true, "p", "n", too_long.as_str(), true, true, true, false),
    ] {
        assert_eq!(
            owner_identity_valid(backend, principal, node, instance, exe, home, cwd),
            expected
        );
    }
}

#[test]
fn launch_mode_table() {
    let cases = [
        (
            true,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            LaunchMode::Direct,
        ),
        (
            false,
            true,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            true,
            LaunchMode::ThreadNative,
        ),
        (
            false,
            true,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            LaunchMode::Scripted,
        ),
        (
            false,
            false,
            true,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            LaunchMode::BrowserNative,
        ),
        (
            false,
            false,
            false,
            true,
            false,
            false,
            false,
            false,
            false,
            true,
            false,
            LaunchMode::HttpNative,
        ),
        (
            false,
            false,
            false,
            false,
            true,
            false,
            false,
            false,
            false,
            false,
            false,
            LaunchMode::LeaseNative,
        ),
        (
            false,
            false,
            false,
            false,
            false,
            true,
            false,
            false,
            false,
            false,
            false,
            LaunchMode::NativeRunner,
        ),
        (
            false,
            false,
            false,
            false,
            false,
            false,
            true,
            false,
            true,
            false,
            false,
            LaunchMode::Scripted,
        ),
        (
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            false,
            LaunchMode::Reject,
        ),
        (
            false,
            true,
            true,
            true,
            true,
            true,
            true,
            true,
            false,
            false,
            true,
            LaunchMode::ThreadNative,
        ),
        (false, false, false, false, false, false, false, false, true, false, false, LaunchMode::Scripted),
        (true, false, false, false, false, false, false, false, true, false, false, LaunchMode::Reject),
        (true, true, false, false, false, false, false, false, false, false, true, LaunchMode::Reject),
    ];
    for (r, t, b, h, l, n, q, w, script, base, empty, expected) in cases {
        assert_eq!(
            launch_mode(r, t, b, h, l, n, q, w, script, base, empty),
            expected
        );
    }
}
