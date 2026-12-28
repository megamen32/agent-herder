use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Real loopback HTTP. The key response completes while the credits body
/// remains incomplete until the caller's own HTTP deadline expires.
#[tokio::test]
async fn credits_body_timeout_preserves_completed_key_cap() {
    let listener = crate::test_ports::loopback_listener_async();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let (release, hold) = tokio::sync::watch::channel(false);
    let server = tokio::spawn(async move {
        let mut requests = tokio::task::JoinSet::new();
        for _ in 0..2 {
            let (mut socket, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
                .await
                .unwrap()
                .unwrap();
            let mut hold = hold.clone();
            requests.spawn(async move {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    assert!(request.len() < 8192);
                    let mut byte = [0];
                    socket.read_exact(&mut byte).await.unwrap();
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                if request.starts_with("GET /api/v1/key HTTP/1.1\r\n") {
                    let body = r#"{"data":{"usage":1.25,"limit":4,"limit_remaining":2.75}}"#;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                    "key"
                } else {
                    assert!(request.starts_with("GET /api/v1/credits HTTP/1.1\r\n"));
                    socket
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 100\r\n\r\n{\"data\":")
                        .await
                        .unwrap();
                    // Synchronize by explicit release, not a guessed sleep.
                    // The client must finish through its independent deadline.
                    if !*hold.borrow() {
                        hold.changed().await.unwrap();
                    }
                    "credits"
                }
            });
        }
        let mut paths = Vec::new();
        while let Some(path) = requests.join_next().await {
            paths.push(path.unwrap());
        }
        paths.sort_unstable();
        paths
    });
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(1))
        .build()
        .unwrap();
    let result = read_key_at(&client, "fixture-only", &base).await;
    release.send(true).unwrap();
    let paths = tokio::time::timeout(Duration::from_secs(6), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(paths, ["credits", "key"]);
    assert_eq!(result["state"], "reported");
    assert!(result["balance_usd"].is_null());
    assert_eq!(result["usage_usd"], 1.25);
    assert_eq!(result["limit_usd"], 4.0);
    assert_eq!(result["limit_remaining_usd"], 2.75);
    assert_eq!(result["limit_reached"], false);
}
