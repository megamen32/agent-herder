use super::*;

    #[test]
    fn http_client_sends_bearer_from_file_and_parses_the_stream() {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut headers = Vec::new();
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                let lower = line.to_ascii_lowercase();
                if let Some(value) = lower.strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                headers.push(lower);
            }
            let mut body = vec![0; length];
            std::io::Read::read_exact(&mut reader, &mut body).unwrap();
            let reply = "event: message\ndata: {\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"structuredContent\":{\"pressed\":true}}}\n\n";
            write!(
                &stream,
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
            (headers, String::from_utf8(body).unwrap())
        });
        let token = std::env::temp_dir().join(format!("herder-bb-token-{}", std::process::id()));
        std::fs::write(&token, "secret-token-value\n").unwrap();
        let client = HttpBrowserMcp {
            endpoint: format!("http://127.0.0.1:{port}/mcp"),
            token_file: token.clone(),
            client_id: "herder-test".into(),
        };
        let result = client.call("browser_key", json!({"key":"Enter"})).unwrap();
        assert_eq!(result["pressed"], true);
        let (headers, body) = server.join().unwrap();
        assert!(
            headers
                .iter()
                .any(|h| h.trim() == "authorization: bearer secret-token-value")
        );
        assert!(
            headers
                .iter()
                .any(|h| h.trim() == "x-bezbrowser-client-id: herder-test")
        );
        let body: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(
            body["params"],
            json!({"name":"browser_key","arguments":{"key":"Enter"}})
        );
        std::fs::remove_file(token).unwrap();
        assert_eq!(
            client.call("x", json!({})).unwrap_err().code,
            "browser_chat_token_unreadable"
        );
    }

    #[test]
    fn http_response_body_loss_is_an_unknown_result_after_dispatch() {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0u8; 4096];
            let _ = std::io::Read::read(&mut stream, &mut request);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\nconnection: close\r\n\r\n{")
                .unwrap();
        });
        let token =
            std::env::temp_dir().join(format!("herder-bb-token-loss-{}", std::process::id()));
        std::fs::write(&token, "secret-token-value").unwrap();
        let client = HttpBrowserMcp {
            endpoint: format!("http://127.0.0.1:{port}/mcp"),
            token_file: token.clone(),
            client_id: "herder-test".into(),
        };

        assert_eq!(
            client.call("browser_key", json!({})).unwrap_err().code,
            "browser_chat_transport_unknown"
        );
        server.join().unwrap();
        std::fs::remove_file(token).unwrap();
    }
