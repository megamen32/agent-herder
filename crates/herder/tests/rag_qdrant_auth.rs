use std::{
    io::{Read, Write},
    net::TcpListener,
    thread,
};

#[tokio::test]
async fn qdrant_credential_is_sent_only_to_qdrant() {
    let qdrant = TcpListener::bind("127.0.0.1:0").unwrap();
    let embeddings = TcpListener::bind("127.0.0.1:0").unwrap();
    let qurl = format!("http://{}", qdrant.local_addr().unwrap());
    let eurl = format!("http://{}", embeddings.local_addr().unwrap());
    let dir = std::env::temp_dir().join(format!("herder-qdrant-auth-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let token = dir.join("token");
    std::fs::write(&token, "synthetic-qdrant-token").unwrap();
    unsafe {
        std::env::set_var("AGENT_HERDER_QDRANT_URL", qurl);
        std::env::set_var("AGENT_HERDER_QDRANT_TOKEN_FILE", &token);
        std::env::set_var("AGENT_HERDER_EMBEDDING_URL", eurl);
        std::env::set_var("AGENT_HERDER_EMBEDDING_TOKEN", "synthetic-embedding-token");
    }
    let server = thread::spawn(move || {
        for n in 0..2 {
            let (mut stream, _) = qdrant.accept().unwrap();
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .unwrap();
            let mut buf = [0; 65536];
            let count = stream.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..count]);
            let authorized = req
                .to_ascii_lowercase()
                .contains("authorization: bearer synthetic-qdrant-token");
            let body = if !authorized {
                "{}"
            } else if n == 0 {
                "{}"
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
    let embed = thread::spawn(move || {
        embeddings.set_nonblocking(true).unwrap();
        for _ in 0..100 {
            if let Ok((mut stream, _)) = embeddings.accept() {
                let mut buf = [0; 65536];
                let count = stream.read(&mut buf).unwrap();
                let request = String::from_utf8_lossy(&buf[..count]);
                assert!(!request.contains("synthetic-qdrant-token"));
                let body = format!(
                    "{{\"data\":[{{\"embedding\":[{}]}}]}}",
                    vec!["0"; 3840].join(",")
                );
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}", body.len()).unwrap();
                return;
            }
            thread::sleep(std::time::Duration::from_millis(50));
        }
    });
    let result = herder::rag::VectorIndex::configured()
        .unwrap()
        .search("synthetic", vec![], 1)
        .await;
    server.join().unwrap();
    embed.join().unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert!(result.is_ok(), "{}", result.err().unwrap());
}
