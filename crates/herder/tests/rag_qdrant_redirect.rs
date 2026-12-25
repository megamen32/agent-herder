use std::{
    io::{Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    thread,
};

#[tokio::test]
async fn qdrant_redirect_is_not_treated_as_success() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let home = std::fs::canonicalize(std::env::var_os("HOME").unwrap()).unwrap();
    let directory = tempfile::Builder::new().prefix("rag-redirect-synthetic-").tempdir_in(home).unwrap();
    std::fs::set_permissions(directory.path(),std::fs::Permissions::from_mode(0o700)).unwrap();
    let state = directory.path().join("rag.json");
    std::fs::write(directory.path().join("rag.json.qwen1024-v1"), r#"{"qwen_activation":{"collection":"agent_herder_sessions_v1_qwen1024_v1","model":"qwen3-embedding-fast-1024-v1","dimensions":1024,"verified":true}}"#).unwrap();
    std::fs::set_permissions(directory.path().join("rag.json.qwen1024-v1"),std::fs::Permissions::from_mode(0o600)).unwrap();
    unsafe {
        std::env::set_var("AGENT_HERDER_RAG_STATE", state);
        std::env::set_var(
            "AGENT_HERDER_QDRANT_URL",
            format!("http://{}", listener.local_addr().unwrap()),
        );
        std::env::set_var("AGENT_HERDER_EMBEDDING_URL", "http://127.0.0.1:1/v1/embeddings");
        std::env::set_var("AGENT_HERDER_EMBEDDING_TOKEN", "fixture-only");
    }
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = [0; 4096];
        stream.read(&mut buf).unwrap();
        stream.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
    });
    let error = herder::rag::VectorIndex::configured()
        .unwrap()
        .search("fixture", vec![], 1)
        .await
        .err()
        .unwrap();
    server.join().unwrap();
    assert_eq!(error, "Qdrant collection: HTTP 307");
}
