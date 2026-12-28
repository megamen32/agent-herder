use super::*;

#[allow(dead_code)]
impl SseBody {
    pub(super) fn new(response: reqwest::Response, limit: usize) -> Self {
        Self {
            response,
            buffer: Vec::new(),
            limit,
        }
    }

    pub(super) async fn next_frame(&mut self) -> Result<Value, &'static str> {
        loop {
            if let Some((at, len)) = (0..self.buffer.len()).find_map(|i| {
                let tail = &self.buffer[i..];
                if tail.starts_with(b"\n\n") {
                    Some((i, 2))
                } else if tail.starts_with(b"\r\n\r\n") {
                    Some((i, 4))
                } else {
                    None
                }
            }) {
                let event = std::str::from_utf8(&self.buffer[..at])
                    .map_err(|_| "gptadmin_stream_protocol")?;
                let data = event
                    .lines()
                    .filter_map(|line| line.strip_prefix("data:"))
                    .map(|line| line.strip_prefix(' ').unwrap_or(line))
                    .collect::<Vec<_>>()
                    .join("\n");
                self.buffer.drain(..at + len);
                if data.is_empty() {
                    continue;
                }
                return serde_json::from_str(&data).map_err(|_| "gptadmin_stream_protocol");
            }
            let chunk = self
                .response
                .chunk()
                .await
                .map_err(|_| "gptadmin_unavailable")?
                .ok_or("gptadmin_stream_closed")?;
            if self.buffer.len() + chunk.len() > self.limit {
                return Err("gptadmin_stream_limit");
            }
            self.buffer.extend_from_slice(&chunk);
        }
    }
}

impl ManagedStream {
    pub(super) async fn next_update(&mut self) -> Result<String, &'static str> {
        let frame = self.body.next_frame().await?;
        if frame["jsonrpc"] != "2.0"
            || frame["method"] != "notifications/resources/updated"
            || frame.pointer("/params/_meta/io.modelcontextprotocol~1subscriptionId")
                != Some(&json!(self.id))
            || frame.pointer("/params/uri").and_then(Value::as_str) != Some(&self.uri)
        {
            return Err("gptadmin_stream_gap");
        }
        Ok(self.uri.clone())
    }
}
