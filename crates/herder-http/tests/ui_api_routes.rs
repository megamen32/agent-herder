//! Every `/api/...` path the web UI calls must be served by this Rust server.
//! The TS web server that used to serve them was deleted (#662); 404s with an
//! empty body then surfaced in the UI as "Свежая история сессии недоступна".
//! `PENDING` lists the UI paths not ported yet: the test fails both when a new
//! unserved path appears and when a pending one gets served (shrink the list).
use regex::Regex;
use std::{collections::BTreeSet, fs, path::Path};

/// UI paths that are not ported to Rust yet. Remove entries as they land.
const PENDING: &[&str] = &[
    "/api/composer/transcription",
    "/api/autopilot/choices",
    "/api/autopilot/choices/select",
    "/api/autopilot/goals/{x}/{x}",
    "/api/autopilot/overview",
    "/api/autopilot/policy",
    "/api/autopilot/sessions/{x}/{x}",
    "/api/fs/dirs",
    "/api/model-launch-verdict",
    "/api/session-autocompact",
    "/api/session-autostart",
    "/api/session-autostart/harnesses/{x}",
    "/api/session-autostart/sessions/{x}/{x}",
    "/api/session-files",
    "/api/session-files/{x}",
    "/api/session-images",
    "/api/session-images/{x}",
    "/api/session-target",
    "/api/sessions/active",
    "/api/sessions/activity/goals",
    "/api/sessions/codex/{x}/service-tier",
    "/api/sessions/label",
    "/api/sessions/minimax-code/{x}/herder-exec-policy",
    "/api/sessions/zcode/{x}/queue-processing",
    "/api/session-target",
    "/api/sessions/active",
    "/api/sessions/activity/goals",
    "/api/sessions/{x}/{x}/convert",
    "/api/sessions/{x}/{x}/inspect",
    "/api/sessions/{x}/{x}/visualization",
    "/api/sessions/{x}/{x}/message-queue/{x}",
    "/api/sessions/{x}/{x}/model",
    "/api/sessions/{x}/{x}/permissions",
    "/api/sessions/{x}/{x}/permissions/{x}",
    "/api/sessions/{x}/{x}/stop",
];

/// Literals that look like API paths but are not requests to this server:
/// the fleet client's base prefix and help text naming a third-party API.
const NOT_REQUESTS: &[&str] = &[
    "/api/fleet",
    "/api/v1/chats",
    "/api/v1/chats/{id}",
    "/api/auth/session",
];

fn sources(dir: &Path, extensions: &[&str], out: &mut Vec<String>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, extensions, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| extensions.contains(&e))
            && !path.to_string_lossy().contains(".test.")
        {
            out.push(fs::read_to_string(&path).unwrap());
        }
    }
}

/// `/api/...` string literals of the UI, with `${...}` holes as `{x}`.
fn ui_paths(texts: &[String]) -> BTreeSet<String> {
    let literal = Regex::new(r#"["'`](/api/[^"'`?#\s]*)"#).unwrap();
    let hole = Regex::new(r"\$\{[^}]*\}").unwrap();
    let clean = Regex::new(r"^/api/[A-Za-z0-9_./{}-]+$").unwrap();
    texts
        .iter()
        .flat_map(|t| {
            literal
                .captures_iter(t)
                .map(|c| hole.replace_all(&c[1], "{x}").into_owned())
        })
        .filter(|p| clean.is_match(p) && !NOT_REQUESTS.contains(&p.as_str()))
        .collect()
}

/// `"/api/..."` literals of the server, with `{name}` captures as `{x}`.
fn server_routes(texts: &[String]) -> BTreeSet<String> {
    let literal = Regex::new(r#""(/api/[^"]*)""#).unwrap();
    let capture = Regex::new(r"\{[^}]*\}").unwrap();
    texts
        .iter()
        .flat_map(|t| {
            literal
                .captures_iter(t)
                .map(|c| capture.replace_all(&c[1], "{x}").into_owned())
        })
        .collect()
}

fn segment_match(ui: &str, route: &str) -> bool {
    if let Some(prefix) = ui.strip_suffix('/') {
        // A literal concatenated with a runtime suffix: "/api/workflows/" + name.
        return route.starts_with(&format!("{prefix}/"));
    }
    let (a, b): (Vec<_>, Vec<_>) = (ui.split('/').collect(), route.split('/').collect());
    a.len() == b.len()
        && a.iter()
            .zip(&b)
            .all(|(x, y)| x == y || *x == "{x}" || *y == "{x}")
}

fn unserved(ui: &BTreeSet<String>, routes: &BTreeSet<String>) -> BTreeSet<String> {
    ui.iter()
        .filter(|p| !routes.iter().any(|r| segment_match(p, r)))
        .cloned()
        .collect()
}

#[test]
fn matching_treats_holes_and_runtime_suffixes_as_wildcards() {
    assert!(segment_match(
        "/api/sessions/{x}/{x}/details",
        "/api/sessions/{x}/{x}/details"
    ));
    assert!(segment_match(
        "/api/sessions/opencode/{x}/details",
        "/api/sessions/{x}/{x}/details"
    ));
    assert!(segment_match("/api/workflows/", "/api/workflows/{x}"));
    assert!(!segment_match(
        "/api/sessions/{x}/{x}/transcript",
        "/api/sessions/{x}/{x}/details"
    ));
    assert!(!segment_match("/api/sessions/active", "/api/sessions"));
    let ui = ui_paths(&["fetch(`/api/sessions/${h}/${id}/details?x=1`); '/api/fleet'".into()]);
    assert_eq!(
        ui,
        BTreeSet::from(["/api/sessions/{x}/{x}/details".to_owned()])
    );
}

#[test]
fn every_ui_api_path_is_served_or_pending() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let (mut ui, mut server) = (Vec::new(), Vec::new());
    sources(&root.join("../../src/web-ui"), &["ts", "tsx"], &mut ui);
    sources(&root.join("src"), &["rs"], &mut server);
    let missing = unserved(&ui_paths(&ui), &server_routes(&server));
    let pending: BTreeSet<String> = PENDING.iter().map(|s| (*s).to_owned()).collect();
    let new: Vec<_> = missing.difference(&pending).collect();
    let ported: Vec<_> = pending.difference(&missing).collect();
    assert!(
        new.is_empty(),
        "UI calls API paths this server does not serve: {new:#?}"
    );
    assert!(
        ported.is_empty(),
        "now served, remove from PENDING: {ported:#?}"
    );
}
