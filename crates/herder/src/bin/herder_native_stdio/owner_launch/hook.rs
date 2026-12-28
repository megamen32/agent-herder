use super::*;

pub(crate) async fn start_workflow_hook_server(
    address: &str,
    secret_path: std::path::PathBuf,
    server: ScopedTaskServer,
) -> Result<(), Box<dyn std::error::Error>> {
    let listener = tokio::net::TcpListener::bind(address).await?;
    herder::application::log_queue::line(format!("agent-herder workflow hooks listening on {address}"));
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let server = server.clone();
            let secret_path = secret_path.clone();
            tokio::spawn(async move {
                if let Err(error) = handle_workflow_hook(stream, secret_path, server).await {
                    herder::application::log_queue::line(format!("workflow hook request failed: {error}"));
                }
            });
        }
    });
    Ok(())
}

pub(crate) async fn handle_workflow_hook(
    mut stream: tokio::net::TcpStream,
    secret_path: std::path::PathBuf,
    server: ScopedTaskServer,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::AsyncReadExt;

    let mut request = Vec::new();
    let header_end = loop {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err("empty webhook request".into());
        }
        request.extend_from_slice(&chunk[..read]);
        if request.len() > 2 * 1024 * 1024 {
            return Err("webhook request too large".into());
        }
        if let Some(end) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break end;
        }
    };
    let header_bytes = &request[..header_end];
    let header_text = std::str::from_utf8(header_bytes)?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().ok_or("missing request line")?;
    let mut request_parts = request_line.split_whitespace();
    if request_parts.next() != Some("POST") {
        return write_hook_response(&mut stream, 405, "method not allowed").await;
    }
    let path = request_parts.next().ok_or("missing request path")?;
    let source = path
        .strip_prefix("/hooks/")
        .filter(|value| !value.is_empty() && !value.contains('/') && !value.contains('?'))
        .ok_or("invalid webhook path")?
        .to_owned();
    let mut content_length = None;
    let mut signature = None;
    let mut event_name = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        match name.to_ascii_lowercase().as_str() {
            "content-length" => content_length = Some(value.trim().parse::<usize>()?),
            "x-hub-signature-256" => signature = Some(value.trim().to_owned()),
            "x-github-event" => event_name = Some(value.trim().to_owned()),
            _ => {}
        }
    }
    let content_length = content_length.ok_or("missing content length")?;
    if content_length > 1024 * 1024 {
        return Err("webhook body too large".into());
    }
    let body_start = header_end + 4;
    while request.len() < body_start + content_length {
        let mut chunk = [0u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err("truncated webhook body".into());
        }
        request.extend_from_slice(&chunk[..read]);
    }
    let body = &request[body_start..body_start + content_length];
    if source == "github" {
        let secret = fs::read(secret_path)?;
        let valid = signature
            .as_deref()
            .is_some_and(|value| herder::workflows::verify_github_signature(&secret, body, value));
        if !valid {
            return write_hook_response(&mut stream, 401, "invalid signature").await;
        }
    }
    let payload: serde_json::Value = serde_json::from_slice(body)?;
    let event = serde_json::json!({
        "source": source,
        "event": event_name.unwrap_or_else(|| "webhook".into()),
        "payload": payload,
    });
    let result = server
        .workflow_trigger(event)
        .await
        .ok_or("workflow trigger unavailable")?;
    let status = if result.is_error == Some(true) {
        500
    } else {
        200
    };
    let body = serde_json::to_string(&result)?;
    write_hook_response(&mut stream, status, &body).await
}

pub(crate) async fn write_hook_response(
    stream: &mut tokio::net::TcpStream,
    status: u16,
    body: &str,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::AsyncWriteExt;
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        405 => "Method Not Allowed",
        _ => "Bad Request",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}
