use super::*;
use std::os::unix::fs::PermissionsExt;

#[tokio::test]
async fn machines_http_reads_and_switches_the_registered_timer() {
    let fixture = tempfile::tempdir().unwrap();
    let config = fixture.path();
    let files = config.join("systemd/user");
    fs::create_dir_all(&files).unwrap();
    for suffix in ["service", "timer"] {
        fs::write(
            files.join(format!("herder-helper-example.{suffix}")),
            format!("{MARKER}\n[Unit]\nDescription=Example helper\n"),
        )
        .unwrap();
    }
    let settings = config.join("agent-herder/helpers");
    fs::create_dir_all(&settings).unwrap();
    fs::write(settings.join("example.env"), "").unwrap();
    let systemctl = config.join("systemctl");
    fs::write(
        &systemctl,
        r#"#!/bin/sh
set -eu
base=${0%/*}
shift 3
case "$1" in
    show)
        unit=$3
        printf 'LoadState=loaded\nFragmentPath=%s/systemd/user/%s\n' "$base" "$unit"
        if [ "$unit" = herder-helper-example.timer ]; then
            if [ -f "$base/on" ]; then
                printf 'UnitFileState=enabled\nActiveState=active\n'
            else
                printf 'UnitFileState=disabled\nActiveState=inactive\n'
            fi
        else
            printf 'ActiveState=inactive\nResult=exit-code\nExecMainStartTimestamp=Tue 2026-12-29 01:02:03 UTC\n'
        fi ;;
    disable)
        [ "$2" = --now ] && [ "$3" = herder-helper-example.timer ]
        mv "$base/on" "$base/off" ;;
    stop)
        [ "$2" = herder-helper-example.service ] ;;
    enable)
        [ "$2" = --now ] && [ "$3" = herder-helper-example.timer ]
        mv "$base/off" "$base/on" ;;
    *) exit 1 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&systemctl, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(config.join("on"), "").unwrap();

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/api/fleet/helpers",
        listener.local_addr().unwrap()
    );
    let units = Units::new(config.to_owned(), systemctl);
    let server = tokio::spawn(async move {
        axum::serve(listener, routes(units)).await.unwrap();
    });
    let client = reqwest::Client::new();
    let get = || client.get(&url).send();
    let response = get().await.unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    let rows: serde_json::Value = response.json().await.unwrap();
    assert_eq!(rows[0]["id"], "example");
    assert_eq!(rows[0]["label"], "Example helper");
    assert_eq!(rows[0]["lastRun"], "Tue 2026-12-29 01:02:03 UTC");
    assert_eq!(rows[0]["fault"], "exit-code");
    assert_eq!(rows[0]["enabled"], true);

    for enabled in [false, true] {
        let response = client
            .put(format!("{url}/example"))
            .json(&serde_json::json!({ "enabled": enabled }))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            response.json::<serde_json::Value>().await.unwrap()["enabled"],
            enabled
        );
        assert_eq!(fixture.path().join("on").exists(), enabled);
    }
    let response = client
        .put(format!("{url}/unmanaged"))
        .json(&serde_json::json!({ "enabled": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
    assert!(fixture.path().join("on").exists());
    server.abort();
}
