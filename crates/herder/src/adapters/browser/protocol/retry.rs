use super::{Provider, RpcError, Runner, Value};

fn delay_ms(attempt: usize, method: &str, params: &Value, error: RpcError) -> Option<u64> {
    if method != "getSessionMessages"
        || params.get("recoverInputId").is_some()
        || !matches!(error, RpcError::Missing | RpcError::Unavailable)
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
        let mut attempt = 0;
        loop {
            let error = match self.dispatch_once(method, params).await {
                Err(error)
                    if self.config.provider == Provider::ChatGpt
                        && self.config.bezbrowser.is_some() =>
                {
                    error
                }
                result => return result,
            };
            let Some(ms) = delay_ms(attempt, method, params, error) else {
                return Err(error);
            };
            attempt += 1;
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
        }
    }
}

#[test]
fn wait_only_for_a_transient_page_miss() {
    let read = "getSessionMessages";
    let delays = (0..5)
        .map(|n| delay_ms(n, read, &Value::Null, RpcError::Missing))
        .collect::<Vec<_>>();
    assert_eq!(delays, [Some(200), Some(400), Some(800), None, None]);
    assert_eq!(
        delay_ms(0, read, &Value::Null, RpcError::Unavailable),
        Some(200)
    );
    assert_eq!(
        delay_ms(0, "sendMessage", &Value::Null, RpcError::Unavailable),
        None
    );
    assert_eq!(
        delay_ms(
            0,
            read,
            &serde_json::json!({"recoverInputId":"a"}),
            RpcError::Missing
        ),
        None
    );
    for error in [RpcError::Identity, RpcError::RateLimited(None)] {
        assert_eq!(delay_ms(0, read, &Value::Null, error), None);
    }
}
