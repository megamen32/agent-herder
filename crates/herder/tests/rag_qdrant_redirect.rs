use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

#[tokio::test]
async fn qdrant_redirect_is_not_treated_as_success() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    unsafe {
        std::env::set_var(
            "AGENT_HERDER_QDRANT_URL",
            format!("http://{}", listener.local_addr().unwrap()),
        );
        std::env::set_var("AGENT_HERDER_EMBEDDING_URL", "http://127.0.0.1:1");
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
    assert!(error.starts_with("Qdrant collection:"), "{error}");
}
