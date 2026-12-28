use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

#[tokio::test]
async fn real_client_reads_synthetic_canary_over_private_gateway() {
    // The old KaLM canary must never authorize this new collection.
    if std::env::var("HERDER_QDRANT_QWEN1024_CANARY").as_deref() != Ok("1") {
        return;
    }
    assert_eq!(
        std::env::var("HERDER_QDRANT_CANARY_COLLECTION").as_deref(),
        Ok(herder::rag::COLLECTION),
        "explicit verified Qwen canary collection required"
    );
    assert!(
        herder::rag::migration_active(&herder::rag::settings()),
        "explicit verified Qwen activation required before canary network access"
    );
    let url = reqwest::Url::parse(&std::env::var("AGENT_HERDER_QDRANT_URL").unwrap()).unwrap();
    assert_eq!(url.scheme(), "https");
    assert!(
        url.host_str()
            .and_then(|host| host.parse::<std::net::IpAddr>().ok())
            .is_some_and(|ip| !ip.is_loopback())
    );
    let ca = std::fs::read(std::env::var_os("AGENT_HERDER_QDRANT_CA_FILE").unwrap()).unwrap();
    let probe = reqwest::Client::builder()
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(5))
        .timeout(std::time::Duration::from_secs(15))
        .add_root_certificate(reqwest::Certificate::from_pem(&ca).unwrap())
        .build()
        .unwrap();
    if let Err(error) = probe
        .get(std::env::var("AGENT_HERDER_QDRANT_URL").unwrap())
        .send()
        .await
    {
        panic!("verified TLS probe: {error:?}");
    }
    let embeddings = TcpListener::bind("127.0.0.1:0").unwrap();
    unsafe {
        std::env::set_var("HTTPS_PROXY", "http://127.0.0.1:1");
        std::env::set_var("NO_PROXY", "127.0.0.1");
        std::env::set_var(
            "AGENT_HERDER_EMBEDDING_URL",
            format!("http://{}/v1/embeddings", embeddings.local_addr().unwrap()),
        );
        std::env::set_var("AGENT_HERDER_EMBEDDING_TOKEN", "synthetic-embedding-token");
    }
    let server = thread::spawn(move || {
        let (mut stream, _) = embeddings.accept().unwrap();
        let mut buf = [0; 65536];
        stream.read(&mut buf).unwrap();
        let body = format!(
            "{{\"model\":\"qwen3-embedding-fast-1024-v1\",\"data\":[{{\"index\":0,\"embedding\":[{}]}}]}}",
            vec!["0"; 1024].join(",")
        );
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}", body.len()).unwrap();
    });
    let hits = herder::rag::VectorIndex::configured().unwrap().search(
        "synthetic gateway canary",
        vec![serde_json::json!({"key":"session_id","match":{"value":"herder-qdrant-gateway-canary-qwen1024-v1"}}), serde_json::json!({"key":"harness","match":{"value":"__gateway_canary__"}})],
        1,
    ).await.expect("private gateway search failed");
    server.join().unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].payload["harness"], "__gateway_canary__");
}
