//! A read that opens a short-lived tab must finish, and close that tab, inside
//! one budget shorter than the owner's response deadline: a future the deadline
//! drops cannot clean up after itself, and its tab would stay open for good.
use super::RpcError;
use std::{future::Future, pin::Pin, time::Duration};
use tokio::time::{Instant, timeout_at};

/// Below the owner's 20 s response deadline, with room left for the close. The page may take ~8 s to
/// load the chat after it was opened.
pub(super) const BUDGET: Duration = Duration::from_secs(19);

/// One diag line per stage of the open-tab read, so a read that overruns its budget shows where.
/// A failed stage names its error (a short code, never page text).
pub(super) fn stage_line<E: std::fmt::Debug>(stage: &str, started: std::time::Instant, outcome: Result<(), &E>) -> String {
    let result = match outcome {
        Ok(()) => "ok".to_owned(),
        Err(error) => format!("failed {}", format!("{error:?}").chars().filter(|c| !c.is_control()).take(100).collect::<String>()),
    };
    format!("chatgpt read-open stage={stage} ms={} {result}", started.elapsed().as_millis())
}

pub(super) type Step<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Open a resource, use it, and always close it; the open and the use share `budget`.
/// Running out of it is `Unavailable` (fail open), never a hang.
pub(super) async fn within<P: Send, T>(
    budget: Duration,
    open: impl Future<Output = Result<P, RpcError>>,
    use_it: impl for<'a> FnOnce(&'a mut P) -> Step<'a, Result<T, RpcError>>,
    close: impl FnOnce(P) -> Step<'static, ()>,
) -> Result<T, RpcError> {
    let until = Instant::now() + budget;
    let mut page = timeout_at(until, open).await.map_err(|_| RpcError::Unavailable)??;
    let result = timeout_at(until, use_it(&mut page)).await.unwrap_or(Err(RpcError::Unavailable));
    close(page).await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    async fn run(open_ms: u64, use_ms: u64, open_ok: bool) -> (Result<u8, RpcError>, Vec<&'static str>) {
        let log = Arc::new(Mutex::new(vec![]));
        let (use_log, close_log) = (log.clone(), log.clone());
        let result = within(
            Duration::from_millis(100),
            async move {
                tokio::time::sleep(Duration::from_millis(open_ms)).await;
                if open_ok { Ok(1u8) } else { Err(RpcError::Identity) }
            },
            move |page: &mut u8| {
                Box::pin(async move {
                    use_log.lock().unwrap().push("use");
                    tokio::time::sleep(Duration::from_millis(use_ms)).await;
                    Ok(*page)
                })
            },
            move |_| Box::pin(async move { close_log.lock().unwrap().push("close") }),
        )
        .await;
        let seen = log.lock().unwrap().clone();
        (result, seen)
    }

    #[test]
    fn a_stage_line_names_the_stage_its_time_and_its_outcome() {
        let started = std::time::Instant::now();
        let line = stage_line::<RpcError>("open", started, Ok(()));
        assert!(line.starts_with("chatgpt read-open stage=open ms="), "{line}");
        assert!(line.ends_with(" ok"), "{line}");
        let failed = stage_line("messages", started, Err(&RpcError::Identity));
        assert!(failed.ends_with(" failed Identity"), "{failed}");
        assert!(stage_line("x", started, Err(&"a\nb".repeat(100))).len() < 160);
    }

    #[tokio::test]
    async fn table_a_slow_read_is_cut_off_and_its_tab_is_always_closed() {
        // (open ms, use ms, open succeeds) -> (result is Ok, steps seen)
        for (open_ms, use_ms, open_ok, ok, steps) in [
            (0, 0, true, true, vec!["use", "close"]),
            (0, 1000, true, false, vec!["use", "close"]),
            (1000, 0, true, false, vec![]),
            (0, 0, false, false, vec![]),
            (60, 60, true, false, vec!["use", "close"]),
        ] {
            let (result, seen) = run(open_ms, use_ms, open_ok).await;
            assert_eq!((result.is_ok(), seen), (ok, steps), "open {open_ms} use {use_ms} ok {open_ok}");
        }
    }
}
