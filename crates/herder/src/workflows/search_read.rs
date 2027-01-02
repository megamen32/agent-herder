//! The workflow's own read port can enter synchronous native readers. Just
//! polling that future under a Tokio timeout cannot interrupt such a poll.
use crate::{
    application::session_search_budget::{SearchBudget, SEARCH_BUDGET},
    auth::identity::ConnectionIdentity,
    mcp::{
        catalog::{Request, Search},
        transport::ApplicationPort,
    },
};
use rmcp::model::CallToolResult;
use std::{sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::Instant};

pub(super) const SEARCH_WORKERS: usize = 2;
const DEADLINE: Duration = Duration::from_secs(4);
const INDEX_RESERVE: Duration = Duration::from_secs(1);

pub(super) fn owns(request: &Request) -> bool {
    matches!(request, Request::Search(Search::Search { .. }))
}

pub(super) async fn call(
    slots: Arc<Semaphore>,
    reads: Arc<dyn ApplicationPort>,
    identity: ConnectionIdentity,
    request: Request,
) -> Result<Option<CallToolResult>, &'static str> {
    let deadline = Instant::now() + DEADLINE;
    // Admission and execution use one deadline. A timed-out worker keeps its
    // permit until it really exits; another search cannot pile up behind it.
    let permit = tokio::time::timeout_at(deadline, slots.acquire_owned())
        .await
        .map_err(|_| "owner_read_timeout")?
        .map_err(|_| "owner_execution_unavailable")?;
    let (caller, budget) = SearchBudget::new(deadline.into_std());
    let budget = budget.with_index_reserve(INDEX_RESERVE);
    let runtime = tokio::runtime::Handle::current();
    let mut task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        runtime.block_on(SEARCH_BUDGET.scope(budget.clone(), async {
            budget.run_while_live(reads.call(&identity, request)).await
        }))
    });
    let result = tokio::time::timeout_at(deadline, &mut task).await;
    drop(caller);
    match result {
        Ok(Ok(Some(answer))) if Instant::now() < deadline => Ok(answer),
        Ok(Err(_)) => Err("owner_execution_unavailable"),
        _ => {
            // Abort only if the blocking task has not started. A running
            // reader keeps admission and observes the closed budget.
            task.abort();
            Err("owner_read_timeout")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_metadata_search_uses_the_workflow_deadline() {
        for (request, expected) in [
            (
                Request::Search(Search::Search {
                    query: "fixture".into(),
                    project_ref: None,
                    cursor: None,
                }),
                true,
            ),
            (
                crate::mcp::catalog::dispatch("session_list", serde_json::json!({}))
                    .unwrap()
                    .request,
                false,
            ),
        ] {
            assert_eq!(owns(&request), expected);
        }
    }
}
