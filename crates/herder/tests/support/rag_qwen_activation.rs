use super::*;

#[test]
fn legacy_optin_alone_is_not_qwen_activation() {
    let f = Fixture::new("codex");
    fs::remove_file(f.home.join("legacy.json.qwen1024-v1")).unwrap();
    let original = fs::read(&f.state).unwrap();
    // This file would fail parsing if opened. Activation refusal comes first.
    fs::write(&f.source, b"not a transcript").unwrap();
    assert_failure(f.cli().output().unwrap(), "indexing paused");
    assert_eq!(fs::read(&f.state).unwrap(), original);
    assert!(!f.home.join("legacy.json.qwen1024-v1").exists());
}
#[test]
fn disabled_optin_and_excluded_project_block_source_loading() {
    let f = Fixture::new("codex");
    fs::write(f.home.join("legacy.json.qwen1024-v1"), json!({
        "options":{"enabled":false},
        "qwen_activation":{"collection":COLLECTION,"model":MODEL,"dimensions":DIMENSIONS,"verified":true}
    }).to_string()).unwrap();
    fs::write(&f.source, b"not a transcript").unwrap();
    assert_failure(f.cli().output().unwrap(), "indexing paused");
    let f = Fixture::new("codex");
    fs::write(f.home.join("legacy.json.qwen1024-v1"), json!({
        "options":{"enabled":true,"harnesses":{"codex":true},"excludedFolders":[f.project]},
        "qwen_activation":{"collection":COLLECTION,"model":MODEL,"dimensions":DIMENSIONS,"verified":true}
    }).to_string()).unwrap();
    fs::write(&f.source, b"not a transcript").unwrap();
    assert_failure(f.cli().output().unwrap(), "RAG scope denied");
}

#[tokio::test]
async fn absent_collection_does_not_embed_create_or_record_attempt() {
    use tokio::io::AsyncWriteExt;
    let f = Fixture::new("codex");
    let qdrant = TcpListener::bind("127.0.0.1:0").unwrap();
    let embeddings = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let qurl = format!("http://{}", qdrant.local_addr().unwrap());
    let eurl = format!("http://{}/v1/embeddings", embeddings.local_addr().unwrap());
    let qthread = thread::spawn(move || {
        let mut stream = qdrant.accept().unwrap().0;
        assert_eq!(request(&mut stream).0, format!("GET /collections/{COLLECTION} HTTP/1.1"));
        respond(&mut stream, "404 Not Found", json!({}));
        qdrant
    });
    let mut command = f.cli();
    command.env("AGENT_HERDER_QDRANT_URL", &qurl).env("AGENT_HERDER_EMBEDDING_URL", &eurl);
    let mut child = tokio::process::Command::from(command);
    child.kill_on_drop(true);
    let output = child.output();
    tokio::pin!(output);
    let mut embeds = 0;
    let result = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            tokio::select! {
                biased;
                connection = embeddings.accept() => {
                    let (mut stream, _) = connection.unwrap();
                    embeds += 1;
                    // A regression receives a bounded synthetic failure, never a real model.
                    stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
                }
                result = &mut output => break result.unwrap(),
            }
        }
    }).await.expect("missing collection must stop promptly");
    let qdrant = qthread.join().unwrap();
    qdrant.set_nonblocking(true).unwrap();
    assert_eq!(embeds, 0, "no source text may be sent to the embedding endpoint");
    assert!(matches!(qdrant.accept(),Err(e) if e.kind()==std::io::ErrorKind::WouldBlock));
    assert!(!f.profile.parent().unwrap().join("rag-qwen1024-v1.receipts").exists());
    assert_failure(result, "collection unavailable");
}
