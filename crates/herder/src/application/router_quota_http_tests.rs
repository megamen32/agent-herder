use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn clock_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

/// Exercise the real ocx_capacity entrypoint in a fresh process with only
/// fixture configuration/credentials. The fake HTTP response updates the
/// cache across a real window reset before the live request returns.
#[tokio::test]
async fn cache_is_sampled_after_failed_live_request() {
    const CHILD: &str = "HERDER_QUOTA_HTTP_TEST_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let result = ocx_capacity().await;
        assert_eq!(result["live_error_class"], "provider_http_error");
        assert_eq!(result["state"], "reported");
        assert_eq!(result["used_percent"], 20.0);
        assert_eq!(result["accounts"][0]["state"], "reported");
        assert_eq!(result["accounts"][0]["used_percent"], 20.0);
        assert!(
            result["accounts"][0]["age_seconds"]
                .as_i64()
                .is_some_and(|age| (0..=5).contains(&age))
        );
        assert!(result["reset_at"].as_i64().unwrap() > clock_ms() / 1000);
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let listener = crate::test_ports::loopback_listener_async();
    let port = listener.local_addr().unwrap().port();
    std::fs::write(
        dir.path().join("config.json"),
        json!({"port":port}).to_string(),
    )
    .unwrap();
    let cache = dir.path().join("codex-quota-cache.json");
    let initial_now = clock_ms();
    std::fs::write(
        &cache,
        json!({"quotas":{"fixture":{"updatedAt":initial_now,"shortPercent":99,
            "weeklyPercent":88}}})
        .to_string(),
    )
    .unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            assert!(request.len() < 8192);
            let mut byte = [0];
            socket.read_exact(&mut byte).await.unwrap();
            request.push(byte[0]);
        }
        assert!(request.starts_with(b"GET /api/quota-pool HTTP/1.1\r\n"));
        // The request itself establishes order. Advance across the next second
        // deliberately; this is the boundary under test, not test synchronization.
        let reset = clock_ms() / 1000 + 1;
        while clock_ms() / 1000 < reset {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let observed = clock_ms();
        std::fs::write(
            cache,
            json!({"quotas":{"fixture":{"updatedAt":observed,"shortPercent":99,
                "shortResetAt":reset,"weeklyPercent":20,"weeklyResetAt":reset+3600}}})
            .to_string(),
        )
        .unwrap();
        socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
    });
    let output = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::process::Command::new(std::env::current_exe().unwrap())
            .arg("--exact")
            .arg(
                "application::router_quota::http_tests::cache_is_sampled_after_failed_live_request",
            )
            .arg("--nocapture")
            .env_clear()
            .env(CHILD, "1")
            .env("HOME", dir.path())
            .env("TMPDIR", dir.path())
            .env("OPENCODEX_HOME", dir.path())
            .env("OPENCODEX_ADMIN_AUTH_TOKEN", "ocx_admin_fixture")
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(Duration::from_secs(6), server)
        .await
        .unwrap()
        .unwrap();
    assert!(
        output.status.success(),
        "fixture child failed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}
