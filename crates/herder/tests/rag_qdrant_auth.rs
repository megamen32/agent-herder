use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::fs::{PermissionsExt, symlink},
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
    let home = std::fs::canonicalize(std::env::var_os("HOME").unwrap()).unwrap();
    let directory = tempfile::Builder::new().prefix("rag-auth-synthetic-").tempdir_in(home).unwrap();
    let dir = directory.path();
    std::fs::set_permissions(dir,std::fs::Permissions::from_mode(0o700)).unwrap();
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
    let marker=dir.join("rag.json.qwen1024-v1");
    let valid=r#"{"options":{"enabled":true},"qwen_activation":{"collection":"agent_herder_sessions_v1_qwen1024_v1","model":"qwen3-embedding-fast-1024-v1","dimensions":1024,"verified":true}}"#;
    std::fs::write(&marker,valid).unwrap();
    std::fs::set_permissions(&marker,std::fs::Permissions::from_mode(0o666)).unwrap();
    assert!(herder::rag::VectorIndex::configured().is_none());
    std::fs::set_permissions(&marker,std::fs::Permissions::from_mode(0o600)).unwrap();
    let other=dir.join("other.json");
    std::fs::rename(&marker,&other).unwrap();
    symlink(&other,&marker).unwrap();
    assert!(herder::rag::VectorIndex::configured().is_none());
    std::fs::remove_file(&marker).unwrap();
    std::fs::rename(&other,&marker).unwrap();
    std::fs::set_permissions(dir,std::fs::Permissions::from_mode(0o770)).unwrap();
    assert!(herder::rag::VectorIndex::configured().is_none());
    std::fs::set_permissions(dir,std::fs::Permissions::from_mode(0o700)).unwrap();
    for socket in [&qdrant,&embeddings] {
        socket.set_nonblocking(true).unwrap();
        assert!(matches!(socket.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
        socket.set_nonblocking(false).unwrap();
    }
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
    assert!(result.is_ok(), "{}", result.err().unwrap());
    withdrawn_activation_does_not_search(&marker).await;
    drop(directory);
}

async fn withdrawn_activation_does_not_search(marker: &std::path::Path) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt, AsyncBufReadExt, BufReader};
    let qdrant = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let embeddings = TcpListener::bind("127.0.0.1:0").unwrap();
    unsafe {
        std::env::set_var("AGENT_HERDER_QDRANT_URL",format!("http://{}",qdrant.local_addr().unwrap()));
        std::env::set_var("AGENT_HERDER_EMBEDDING_URL",format!("http://{}/v1/embeddings",embeddings.local_addr().unwrap()));
    }
    let marker=marker.to_owned();
    let embed=thread::spawn(move || {
        let (mut stream,_)=embeddings.accept().unwrap();
        let mut buf=[0;4096];
        assert!(stream.read(&mut buf).unwrap()>0);
        // Exact deterministic barrier: revoke before returning the mock embedding.
        std::fs::remove_file(marker).unwrap();
        let body=serde_json::json!({"model":"qwen3-embedding-fast-1024-v1","data":[{"index":0,"embedding":vec![0.0;1024]}]}).to_string();
        write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",body.len()).unwrap();
    });
    let index=herder::rag::VectorIndex::configured().unwrap();
    let mut search = tokio::spawn(async move {index.search("synthetic",vec![],1).await});
    let mut requests=0;
    let result=tokio::time::timeout(std::time::Duration::from_secs(5),async {
        loop {
            tokio::select! {
                biased;
                connection=qdrant.accept()=>{
                    let (stream,_)=connection.unwrap();
                    let mut reader=BufReader::new(stream);
                    let mut line=String::new();
                    assert!(reader.read_line(&mut line).await.unwrap()>0);
                    let mut length=0;
                    loop {
                        line.clear();
                        assert!(reader.read_line(&mut line).await.unwrap()>0);
                        if line=="\r\n" {break;}
                        if let Some((key,value))=line.split_once(':') {
                            if key.eq_ignore_ascii_case("content-length") {length=value.trim().parse::<usize>().unwrap();}
                        }
                    }
                    let mut body=vec![0;length];
                    reader.read_exact(&mut body).await.unwrap();
                    let mut stream=reader.into_inner();
                    requests+=1;
                    let body=if requests==1 {
                        r#"{"status":"ok","result":{"config":{"params":{"vectors":{"size":1024,"distance":"Cosine"}}}}}"#
                    } else { r#"{"result":[]}"# };
                    stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                }
                result=&mut search=>break result.unwrap(),
            }
        }
    }).await.expect("synthetic request must settle");
    embed.join().unwrap();
    assert_eq!(requests,1,"collection GET only; no search after withdrawal");
    assert_eq!(result.err().as_deref(),Some("Qwen migration not activated"));
}
