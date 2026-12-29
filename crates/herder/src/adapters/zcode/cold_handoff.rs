//! Effect edge of the ZCode cold Queue handoff: the Rust twin of `sendHerderQueuedMessage`
//! in `src/adapters/zcode.ts` up to the native send. It reads the persisted and live
//! state, crosses the lifecycle boundary with a V4 subscription (the residency lease),
//! proves the state again. Every decision is in `cold_send`, `plan` or `send`; this file
//! only sequences reads and the subscription. The queued send on the proven lease is in
//! `send`, reached from `write_serve`, which also closes the lease on every path.
pub mod plan;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod send;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::cold_continuation::{Failure, Preflight};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::cold_read;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::cold_send::{self, Refusal, Request};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::connection::ZcodeInstance;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::connection::queue::QueueSubscription;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use plan::Verdict;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::Path;

/// What the edge needs from its process: the native store, the instance and the human-stop
/// hold source. `held` is consulted at every stop check. The workspace is the session's
/// persisted one (`Preflight::workspace_path`), as in the TS path, never the caller's.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub struct Handoff<'a> {
    pub native: &'a Path,
    pub instance: ZcodeInstance,
    pub held: &'a dyn Fn(&str) -> bool,
}

/// A proven cold continuation. The subscription is the residency lease for the send and
/// must be closed by the caller on every path.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub struct Prepared {
    pub subscription: QueueSubscription,
    pub before: Preflight,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl Prepared {
    pub async fn close(self) {
        self.subscription.close().await;
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn refuse<T>(outcome: Result<T, Refusal>) -> Result<T, Verdict> {
    outcome.map_err(|refusal| Verdict::Refused(refusal.reason()))
}

/// Failure before the boundary: the preparation is refused, nothing was loaded.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn before_boundary(code: Failure) -> Verdict {
    plan::fail(false, Some(code))
}

/// Opens the lease and proves the prepared continuation. Every refusal before the boundary
/// is returned as `Verdict::Refused`; the lease is opened only after all pre-checks pass.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub async fn prepare(
    handoff: &Handoff<'_>,
    session: &str,
    supported: bool,
    request: Request<'_>,
) -> Result<Prepared, Verdict> {
    refuse(cold_send::admit(supported, request))?;
    refuse(cold_send::pre_stop((handoff.held)(session)))?;
    let before = cold_read::preflight(handoff.native, session).map_err(before_boundary)?;
    let first =
        cold_read::read_live(handoff.instance.clone(), &before.workspace_path, session).await;
    refuse(cold_send::idle_read(session, &first))?;
    refuse(cold_send::pre_stop((handoff.held)(session)))?;
    plan::guard(&before, cold_read::preflight(handoff.native, session)).map_err(before_boundary)?;

    // The lifecycle boundary: subscribing may restore the session. From here on every
    // failure means the boundary was crossed and admission is unknown.
    let mut subscription = QueueSubscription::open_cold(
        handoff.instance.clone(),
        Path::new(&before.workspace_path),
        session,
    )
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
#[cfg(any(target_os = "linux", target_os = "macos"))]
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
