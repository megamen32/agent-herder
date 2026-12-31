//! The question reads of one look go to the node a few at a time. The node has
//! a few read slots and refuses at once what does not fit (`node_busy`), so a
//! look that asks every source together loses most of them to itself.
use crate::panel::busy::{READ_RETRY_DELAYS_MS, transient};
use rmcp::model::CallToolResult;
use std::{future::Future, time::Duration};
use tokio::sync::Semaphore;

/// Question reads of one look that run at once.
const AT_ONCE: usize = 2;

pub(super) fn gate() -> Semaphore {
    Semaphore::new(AT_ONCE)
}

fn busy(result: Option<&CallToolResult>) -> bool {
    result.is_some_and(|r| {
        r.is_error == Some(true)
            && r.structured_content.as_ref().and_then(|c| c["code"].as_str()).is_some_and(transient)
    })
}

/// One read in its turn, asked again while the node is momentarily full.
pub(super) async fn read<F, Fut>(gate: &Semaphore, mut ask: F) -> Option<CallToolResult>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<CallToolResult>>,
{
    let _turn = gate.acquire().await.ok();
    let mut result = ask().await;
    for delay in READ_RETRY_DELAYS_MS {
        if !busy(result.as_ref()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(delay)).await;
        result = ask().await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// A node like the real one: eight read slots, some taken by others, no waiting.
    #[tokio::test]
    async fn a_look_at_many_sources_is_not_refused_by_the_node_it_asks() {
        let node = Semaphore::new(8);
        let _others = node.try_acquire_many(5).unwrap();
        let gate = gate();
        let results = futures_util::future::join_all((0..13).map(|_| {
            read(&gate, || async {
                let Ok(_slot) = node.try_acquire() else {
                    return Some(CallToolResult::structured_error(json!({"code":"node_busy"})));
                };
                tokio::time::sleep(Duration::from_millis(5)).await;
                Some(CallToolResult::structured(json!({"questions":[]})))
            })
        }))
        .await;
        assert!(results.iter().all(|r| !busy(r.as_ref())), "{results:?}");
    }
}
