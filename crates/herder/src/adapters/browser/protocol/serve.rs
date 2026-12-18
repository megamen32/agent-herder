//! Browser RPC server loop.

use super::super::Config;
use super::request::*;
use super::runner::*;
use super::*;
use serde_json::{Value, json};
use std::io;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite};

pub(in crate::adapters::browser) async fn serve(
    config: Config,
    mut input: impl AsyncBufRead + Unpin,
    mut output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let mut runner = Runner {
        config,
        initialized: false,
        ready: false,
        sessions: None,
    };
    let mut line = Vec::new();
    let transport = async {
        loop {
            line.clear();
            let size = (&mut input)
                .take(MAX_FRAME as u64 + 1)
                .read_until(b'\n', &mut line)
                .await?;
            if size == 0 {
                break;
            }
            if size > MAX_FRAME || !line.ends_with(b"\n") {
                if !line.ends_with(b"\n") {
                    loop {
                        let buffered = input.fill_buf().await?;
                        if buffered.is_empty() {
                            break;
                        }
                        if let Some(end) = buffered.iter().position(|byte| *byte == b'\n') {
                            input.consume(end + 1);
                            break;
                        }
                        let size = buffered.len();
                        input.consume(size);
                    }
                }
                write_response(
                    &mut output,
                    &Value::Null,
                    RpcError::TooLarge.frame(&Value::Null),
                )
                .await?;
                continue;
            }
            if line.iter().all(u8::is_ascii_whitespace) {
                continue;
            }
            let parsed: Value = match serde_json::from_slice(&line) {
                Ok(req) => req,
                Err(_) => {
                    write_response(
                        &mut output,
                        &Value::Null,
                        RpcError::Parse.frame(&Value::Null),
                    )
                    .await?;
                    continue;
                }
            };
            let (id, method, params) = match request(&parsed) {
                Ok(request) => request,
                Err(e) => {
                    write_response(&mut output, &Value::Null, e.frame(&Value::Null)).await?;
                    continue;
                }
            };
            let result = runner.dispatch(method, params).await;
            let shutdown = method == "shutdown" && result.is_ok();
            let response = match result {
                Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":value}),
                // Legacy callers keep the exact refusal; hint-aware callers decide at the cap.
                Err(RpcError::TabLimit(_) | RpcError::TabAsk)
                    if !crate::adapters::ahap::tab_limit::hints(method, params) =>
                {
                    RpcError::TabLimit([0; 8]).frame(id)
                }
                Err(RpcError::TabAsk) => runner.tab_ask(id).await,
                Err(error) => error.frame(id),
            };
            write_response(&mut output, id, response).await?;
            if shutdown {
                break;
            }
        }
        Ok::<(), io::Error>(())
    }
    .await;
    // Transport errors also reconcile the owned task before this scope ends.
    if let Some(sessions) = &mut runner.sessions {
        sessions.prepare_close().await.map_err(|_| {
            io::Error::other("answer-ready cleanup unconfirmed; owned target was not released")
        })?;
    }
    if let Some(sessions) = runner.sessions.take() {
        sessions.close().await;
    }
    transport
}
