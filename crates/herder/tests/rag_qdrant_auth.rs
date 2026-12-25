use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    thread,
};

#[tokio::test]
async fn qdrant_credential_is_sent_only_to_qdrant() {
    let qdrant = TcpListener::bind("127.0.0.1:0").unwrap();
    let embeddings = TcpListener::bind("127.0.0.1:0").unwrap();
    let qaddr = qdrant.local_addr().unwrap();
    let eaddr = embeddings.local_addr().unwrap();
    let qurl = format!("http://{qaddr}");
    let eurl = format!("http://{eaddr}/v1/embeddings");
    let dir = std::env::temp_dir().join(format!("herder-qdrant-auth-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let state = dir.join("rag.json");
    std::fs::write(&state, r#"{"options":{"enabled":true,"harnesses":{"codex":true}}}"#).unwrap();
    let token = dir.join("token");
    std::fs::write(&token, "synthetic-qdrant-token").unwrap();
    unsafe {
        std::env::set_var("AGENT_HERDER_RAG_STATE", &state);
        std::env::set_var("AGENT_HERDER_QDRANT_URL", qurl);
        std::env::set_var("AGENT_HERDER_QDRANT_TOKEN_FILE", &token);
        std::env::set_var("AGENT_HERDER_EMBEDDING_URL", eurl);
        std::env::set_var("AGENT_HERDER_EMBEDDING_TOKEN", "synthetic-embedding-token");
    }
    assert!(herder::rag::VectorIndex::configured().is_none());
    std::fs::write(dir.join("rag.json.qwen1024-v1"), r#"{"options":{"enabled":true},"qwen_activation":{"collection":"agent_herder_sessions_v1_qwen1024_v1","model":"qwen3-embedding-fast-1024-v1","dimensions":1024,"verified":true}}"#).unwrap();
    let server = thread::spawn(move || {
        for n in 0..4 {
            let (mut stream, _) = qdrant.accept().unwrap();
            let mut buf = [0; 65536];
            let count = stream.read(&mut buf).unwrap();
            if count == 0 {
                return;
            }
            let req = String::from_utf8_lossy(&buf[..count]);
            let authorized = req
                .to_ascii_lowercase()
                .contains("authorization: bearer synthetic-qdrant-token");
            let body = if !authorized {
                "{}"
            } else if n < 2 {
                r#"{"status":"ok","result":{"config":{"params":{"vectors":{"size":3840,"distance":"Cosine"}}}}}"#
            } else if n == 2 {
                r#"{"status":"ok","result":{"config":{"params":{"vectors":{"size":1024,"distance":"Cosine"}}}}}"#
            } else {
                r#"{"result":[]}"#
            };
            let status = if authorized {
                "200 OK"
            } else {
                "401 Unauthorized"
            };
            write!(stream, "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}", body.len()).unwrap();
            if !authorized {
                return;
            }
        }
    });
    assert!(!herder::rag::qdrant_ready().await);
    let invalid = tokio::time::timeout(std::time::Duration::from_secs(2),
        herder::rag::VectorIndex::configured().unwrap().search("synthetic", vec![], 1))
        .await.expect("incompatible collection must be refused before embedding");
    assert_eq!(invalid.err().as_deref(), Some("incompatible collection"));
    embeddings.set_nonblocking(true).unwrap();
    assert!(matches!(embeddings.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    embeddings.set_nonblocking(false).unwrap();
    let embed = thread::spawn(move || {
        let (mut stream, _) = embeddings.accept().unwrap();
        let mut buf = [0; 65536];
        let count = stream.read(&mut buf).unwrap();
        if count == 0 {
            return;
        }
        let request = String::from_utf8_lossy(&buf[..count]);
        assert!(!request.contains("synthetic-qdrant-token"));
        let body = format!(
            "{{\"model\":\"qwen3-embedding-fast-1024-v1\",\"data\":[{{\"index\":0,\"embedding\":[{}]}}]}}",
            vec!["0"; 1024].join(",")
        );
        write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}", body.len()).unwrap();
    });
    let result = herder::rag::VectorIndex::configured()
        .unwrap()
        .search("synthetic", vec![], 1)
        .await;
    drop(TcpStream::connect(qaddr));
    drop(TcpStream::connect(eaddr));
    server.join().unwrap();
    embed.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(result.is_ok(), "{}", result.err().unwrap());
}
