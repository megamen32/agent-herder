use super::{Provider, RpcError, Runner, Sessions, Value, session_id};

fn ordinary_read(method: &str, params: &Value) -> bool {
    matches!(method, "getSession" | "getSessionMessages") && params.get("recoverInputId").is_none()
}

/// A read that failed later than this did not miss a tab in transition: it had its time.
const QUICK_MISS_MS: u64 = 3_000;

/// Pure: the pause before the read is begun again, `None` when it is not. `held_ms` is how long the call holds the runner
/// already: every other chat of the profile waits for it, and its asker leaves after 20 s (live 25.12: four tries of a slow
/// read held a profile for two minutes).
fn delay_ms(attempt: usize, held_ms: u64, method: &str, params: &Value, error: RpcError) -> Option<u64> {
    if held_ms > QUICK_MISS_MS || !ordinary_read(method, params) || !matches!(error, RpcError::Missing | RpcError::Unavailable)
    {
        return None;
    }
    [200, 400, 800].get(attempt).copied()
}

impl Runner {
    pub(super) async fn dispatch(
        &mut self,
        method: &str,
        params: &Value,
    ) -> Result<Value, RpcError> {
        if self.config.provider != Provider::ChatGpt
            || self.config.bezbrowser.is_none()
            || !self.ready
            || !ordinary_read(method, params)
        {
            return Box::pin(self.dispatch_once(method, params)).await;
        }
        let mut attempt = 0;
        let started = std::time::Instant::now();
        loop {
            let mut result = Box::pin(self.dispatch_once(method, params)).await;
            if self.sessions.is_none()
                && matches!(
                    result,
                    Err(RpcError::Missing | RpcError::Unavailable) | Ok(Value::Null)
                )
            {
                // A restored tab can have a new id and no route label. Never retain a passive lease for writes.
                match Sessions::mounted_reader(&self.config, session_id(params)?).await {
                    Ok(Some(reader)) => {
                        self.sessions = Some(reader);
                        result = Box::pin(self.dispatch_once(method, params)).await;
                        if let Some(reader) = self.sessions.take() {
                            reader.close().await;
                            self.resume_kept();
                        }
                    }
                    Ok(None) => (),
                    Err(error) => result = Err(error),
                }
            }
            let error = match result {
                Err(error) => error,
                Ok(Value::Null) => RpcError::Missing,
                Ok(value) => return Ok(value),
            };
            let Some(ms) = delay_ms(attempt, started.elapsed().as_millis() as u64, method, params, error) else {
                return result;
            };
            attempt += 1;
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
        }
    }
}

#[test]
fn cold_reader_is_never_a_writer_or_receipt_probe() {
    assert!(ordinary_read("getSession", &Value::Null));
    assert!(ordinary_read("getSessionMessages", &Value::Null));
    assert!(!ordinary_read("sendMessage", &Value::Null));
    assert!(!ordinary_read(
        "getSessionMessages",
        &serde_json::json!({"recoverInputId":"a"})
    ));
}

#[test]
fn table_a_read_that_took_long_is_not_begun_again() {
    for (attempt, held_ms, expected) in [(0, 0, Some(200)), (0, QUICK_MISS_MS, Some(200)), (0, QUICK_MISS_MS + 1, None), (1, 1_000, Some(400)), (2, 20_000, None)] {
        assert_eq!(delay_ms(attempt, held_ms, "getSessionMessages", &Value::Null, RpcError::Unavailable), expected, "{attempt} {held_ms}");
    }
}

#[test]
fn wait_only_for_a_transient_page_miss() {
    let read = "getSessionMessages";
    let delays = (0..5)
        .map(|n| delay_ms(n, 0, read, &Value::Null, RpcError::Missing))
        .collect::<Vec<_>>();
    assert_eq!(delays, [Some(200), Some(400), Some(800), None, None]);
    assert_eq!(
        delay_ms(0, 0, read, &Value::Null, RpcError::Unavailable),
        Some(200)
    );
    assert_eq!(
        delay_ms(0, 0, "sendMessage", &Value::Null, RpcError::Unavailable),
        None
    );
    assert_eq!(
        delay_ms(
            0,
            0,
            read,
            &serde_json::json!({"recoverInputId":"a"}),
            RpcError::Missing
        ),
        None
    );
    for error in [RpcError::Identity, RpcError::RateLimited(None)] {
        assert_eq!(delay_ms(0, 0, read, &Value::Null, error), None);
    }
}
