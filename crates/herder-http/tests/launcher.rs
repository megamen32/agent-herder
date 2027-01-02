//! Real launcher, isolated private authority, curl and a loopback-only test issuer.
#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{application::target_gate::acquire_pinned, store::Writer};
use rusqlite::{Connection, functions::FunctionFlags};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
    process::Command,
};

#[path = "fixtures/grants.rs"]
mod grants;

fn isolated_root() -> tempfile::TempDir {
    let root = tempfile::Builder::new()
        .prefix("herder-http-")
        .tempdir_in(std::env::var_os("HOME").unwrap())
        .unwrap();
    let db = root.path().join("state.db");
    drop(Writer::create_file(&db).unwrap());
    let conn = Connection::open(&db).unwrap();
    for (version, sql) in [
        (
            1,
            include_str!("../../herder/src/store/migration_v1_v2.sql"),
        ),
        (
            2,
            include_str!("../../herder/src/store/migration_v2_v3.sql"),
        ),
    ] {
        conn.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8,
            move |_| Ok(version),
        )
        .unwrap();
        conn.execute_batch(sql).unwrap();
    }
    drop(conn);
    let gate = root.path().join("gate");
    let file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(&gate)
        .unwrap();
    let meta = file.metadata().unwrap();
    let pin = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
    let mut writer = Writer::open_file(&db).unwrap();
    writer
        .initialize_fresh_stop_authority(&pin, "generation", "fixture")
        .unwrap();
    writer.migrate_search_v4(&pin).unwrap();
    drop(pin);
    fs::copy(
        env!("CARGO_BIN_EXE_http-test-peer"),
        root.path().join("peer"),
    )
    .unwrap();
    root
}

fn scenario(mode: &str) {
    let root = isolated_root();
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let status = Command::new("python3")
        .arg(fixtures.join("serving.py"))
        .arg(env!("CARGO_BIN_EXE_herder-http"))
        .arg(mode)
        .arg(root.path())
        .env("HOME", root.path())
        .env("NO_PROXY", "*")
        .status()
        .unwrap();
    assert!(status.success(), "{mode} HTTP scenario failed");
}
#[test]
fn plain_cabinet_pages_load_directly_without_claiming_api_or_unknown_routes() {
    scenario("plain-pages")
}
#[test]
fn shutdown_cuts_off_stalled_http_stream_before_systemd_deadline() {
    scenario("drain")
}
#[test]
fn none_loopback_create_deliver_and_panel() {
    scenario("none")
}
#[test]
fn qdrant_readiness_uses_the_real_http_process() {
    scenario("qdrant-readiness")
}
#[test]
fn qdrant_private_gateway_canary() {
    if std::env::var("HERDER_QDRANT_REAL_TEST").as_deref() == Ok("1") {
        scenario("qdrant-real")
    }
}
#[test]
fn forward_auth_trusted_peer_and_owner() {
    scenario("forward-auth")
}
#[test]
fn oidc_claims_rotation_discovery_and_metadata() {
    scenario("oidc")
}
#[test]
fn oauth_lock_challenge_registration_identity_and_panel_scope() {
    scenario("oauth-lock")
}
#[test]
fn https_origin_explicit_mode_none_keeps_the_oauth_door_off() {
    scenario("https-origin")
}
