//! Effect edge of the ZCode cold Queue handoff: the Rust twin of `sendHerderQueuedMessage`
//! in `src/adapters/zcode.ts` up to the native send. It reads the persisted and live
//! state, crosses the lifecycle boundary with a V4 subscription (the residency lease),
//! proves the state again and returns the lease. Every decision is in `cold_send` or
//! `plan`; this file only sequences reads and the subscription. The send itself is not
//! wired here: the Writer path and the human-stop source are still missing (ROADMAP).
pub mod plan;

use super::cold_continuation::{Failure, Preflight};
use super::cold_read;
use super::cold_send::{self, Refusal, Request};
use super::connection::ZcodeInstance;
use super::connection::queue::QueueSubscription;
use plan::Verdict;
use std::path::Path;

/// What the edge needs from its process: the native store, the instance, the workspace
/// and the human-stop hold source. `held` is consulted at every stop check.
pub struct Handoff<'a> {
    pub native: &'a Path,
    pub instance: ZcodeInstance,
    pub cwd: &'a str,
    pub held: &'a dyn Fn(&str) -> bool,
}

/// A proven cold continuation. The subscription is the residency lease for the send and
/// must be closed by the caller on every path.
pub struct Prepared {
    pub subscription: QueueSubscription,
    pub before: Preflight,
}

impl Prepared {
    pub async fn close(self) {
        self.subscription.close().await;
    }
}

fn refuse<T>(outcome: Result<T, Refusal>) -> Result<T, Verdict> {
    outcome.map_err(|refusal| Verdict::Refused(refusal.reason()))
}

/// Failure before the boundary: the preparation is refused, nothing was loaded.
fn before_boundary(code: Failure) -> Verdict {
    plan::fail(false, Some(code))
}

/// Opens the lease and proves the prepared continuation. Every refusal before the boundary
/// is returned as `Verdict::Refused`; the lease is opened only after all pre-checks pass.
pub async fn prepare(
    handoff: &Handoff<'_>,
    session: &str,
    supported: bool,
    request: Request<'_>,
) -> Result<Prepared, Verdict> {
    refuse(cold_send::admit(supported, request))?;
    refuse(cold_send::pre_stop((handoff.held)(session)))?;
    let before = cold_read::preflight(handoff.native, session).map_err(before_boundary)?;
    let first = cold_read::read_live(handoff.instance.clone(), handoff.cwd, session).await;
    refuse(cold_send::idle_read(session, &first))?;
    refuse(cold_send::pre_stop((handoff.held)(session)))?;
    plan::guard(&before, cold_read::preflight(handoff.native, session)).map_err(before_boundary)?;

    // The lifecycle boundary: a V4 subscription may restore the session. From here on
    // every failure means the boundary was crossed and admission is unknown.
    let mut subscription =
        QueueSubscription::open(handoff.instance.clone(), Path::new(handoff.cwd), session)
            .await
            .map_err(|_| plan::fail(true, None))?;
    match verify(handoff, session, &before, &mut subscription).await {
        Ok(()) => Ok(Prepared {
            subscription,
            before,
        }),
        Err(verdict) => {
            subscription.close().await;
            Err(verdict)
        }
    }
}

/// Post-boundary proofs of `plan::settle_first` and `plan::settle_final`, with a fresh
/// queue snapshot between them, in the order the TS path reads them.
async fn verify(
    handoff: &Handoff<'_>,
    session: &str,
    before: &Preflight,
    subscription: &mut QueueSubscription,
) -> Result<(), Verdict> {
    let crossed = |code: Failure| plan::fail(true, Some(code));
    let unknown = || plan::fail(true, None);
    let current = subscription.loaded().await.map_err(|_| unknown())?;
    let held = (handoff.held)(session);
    let persisted = cold_read::preflight(handoff.native, session);
    plan::settle_first(
        before,
        &current,
        &subscription.queue_json(),
        held,
        persisted,
    )
    .map_err(crossed)?;

    let queue = subscription.fresh_queue().await.map_err(|_| unknown())?;
    let final_runtime = subscription.loaded().await.map_err(|_| unknown())?;
    let held = (handoff.held)(session);
    let persisted = cold_read::preflight(handoff.native, session);
    plan::settle_final(before, &final_runtime, &queue, held, persisted).map_err(crossed)
}
