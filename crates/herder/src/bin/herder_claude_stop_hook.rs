//! Stop hook (harness name is the first argument): tell the process-owned autopilot that a turn ended, never block the stop.
//! Fail open: any error or timeout prints `{}` and exits 0.
#[path = "herder_claude_stop_hook/core.rs"]
mod core;

use std::{env, io::Read, time::Duration};

fn read_tail(path: &str) -> Option<String> {
    use std::io::{Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let start = size.saturating_sub(core::TRANSCRIPT_TAIL_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(core::TRANSCRIPT_TAIL_BYTES).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(core::trim_partial_head(&text, start > 0).to_owned())
}

async fn notify(payload: serde_json::Value) {
    let base = env::var("AGENT_HERDER_URL").unwrap_or_else(|_| "http://127.0.0.1:18787".into());
    let Ok(client) = reqwest::Client::builder().timeout(Duration::from_millis(1200)).build() else { return };
    let mut request = client.post(format!("{base}/api/autopilot/stop")).json(&payload);
    if let Ok(token) = env::var("AGENT_HERDER_HTTP_TOKEN") {
        request = request.bearer_auth(token);
    }
    let _ = request.send().await;
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let harness = env::args().nth(1).unwrap_or_default();
    let mut raw = String::new();
    let _ = std::io::stdin().read_to_string(&mut raw);
    if let (false, Some(input)) = (harness.is_empty(), core::parse_input(&raw)) {
        let ctx = input.transcript_path.as_deref().and_then(read_tail).map(|t| core::transcript_context(&t)).unwrap_or_default();
        if let Some(payload) = core::stop_payload(&harness, &input, &ctx) {
            notify(payload).await;
        }
    }
    println!("{}", core::hook_answer());
}
