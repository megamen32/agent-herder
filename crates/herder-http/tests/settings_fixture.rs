#[path = "../src/operator/mod.rs"]
mod operator;
use serde_json::{Value, json};
use std::{fs, time::Duration};
#[tokio::test]
async fn owner_reads_indexing() {
    let dir = std::env::temp_dir().join(format!("settings-fixture-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let path = dir.join("index.json");
    let router = operator::routes(path.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let endpoint = format!("{origin}/api/settings/background-indexing");
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let response = client.get(&endpoint).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({"enabled":true})
    );
    assert_eq!(
        client
            .put(&endpoint)
            .json(&json!({"enabled":false}))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    for enabled in [false, true] {
        let response = client
            .put(&endpoint)
            .header("origin", &origin)
            .json(&json!({"enabled":enabled}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(
            serde_json::from_slice::<Value>(&fs::read(&path).unwrap()).unwrap()["enabled"],
            enabled
        );
    }
    server.abort();
    fs::remove_dir_all(dir).unwrap();
}
