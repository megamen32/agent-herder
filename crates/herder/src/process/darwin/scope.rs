//! Darwin owned-coalition scope: capture, verify, initialize, reap, and emptiness proofs.

use super::super::{DarwinCoalitionScope, ProcessTreeScope};
use super::ffi::*;
use super::identity::*;
use super::launchctl::*;
use super::types::*;
use std::io;

pub(crate) fn capture_owned_scope(execution_ref: &str) -> io::Result<Option<ProcessTreeScope>> {
    let (Ok(domain), Ok(job_label)) = (std::env::var(DOMAIN_ENV), std::env::var(LABEL_ENV)) else {
        return Ok(None);
    };
    native_apis()?;
    if !valid_domain(&domain)
        || job_label != label(execution_ref)
        || unsafe { libc::getppid() } != 1
    {
        return Err(io::Error::other(
            "worker is not the declared private launchd job",
        ));
    }
    let result = launchctl(&["print", &format!("{domain}/{job_label}")])?;
    if !result.status.success() || output_pid(&result.stdout) != Some(std::process::id()) {
        return Err(io::Error::other(
            "launchd worker identity could not be verified",
        ));
    }
    let id = coalition_id(std::process::id())?;
    if task_counts(id)?.active()? != 1 {
        return Err(io::Error::other(
            "launchd coalition is not initially exclusive",
        ));
    }
    Ok(Some(ProcessTreeScope::DarwinCoalition(
        DarwinCoalitionScope {
            coalition_id: id,
            boot_id: boot_id()?,
            launchd_domain: domain,
            launchd_label: job_label,
        },
    )))
}
pub(super) fn current_owned_scope(
    scope: Option<&ProcessTreeScope>,
) -> io::Result<&DarwinCoalitionScope> {
    let Some(ProcessTreeScope::DarwinCoalition(scope)) = scope else {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "private launchd coalition required",
        ));
    };
    if scope.boot_id != boot_id()? || coalition_id(std::process::id())? != scope.coalition_id {
        return Err(io::Error::other("worker coalition identity changed"));
    }
    Ok(scope)
}
pub(crate) fn initialize_supervision(scope: Option<&ProcessTreeScope>) -> io::Result<()> {
    native_apis()?;
    let scope = current_owned_scope(scope)?;
    if task_counts(scope.coalition_id)?.active()? != 1 {
        return Err(io::Error::other(
            "worker coalition contains unrelated tasks",
        ));
    }
    Ok(())
}
pub(crate) struct ReapedChildren {
    pub failed: bool,
    pub none_remaining: bool,
}
pub(crate) fn reap_adopted(scope: Option<&ProcessTreeScope>) -> io::Result<ReapedChildren> {
    let scope = current_owned_scope(scope)?;
    // Darwin reparents orphans to launchd, so only the root Child's exit is
    // available. Atomic resource-coalition counters prove all tasks stopped.
    Ok(ReapedChildren {
        failed: false,
        none_remaining: task_counts(scope.coalition_id)?.active()? == 1,
    })
}

pub(crate) fn scope_proven_empty(scope: &ProcessTreeScope) -> bool {
    let ProcessTreeScope::DarwinCoalition(scope) = scope else {
        return false;
    };
    if boot_changed(&scope.boot_id) {
        return true;
    }
    // Coalition IDs are unique within a boot. The kernel only reaps a
    // terminated coalition after its last task exits, so ESRCH is also proof.
    match task_counts(scope.coalition_id) {
        Ok(counts) => counts.active().is_ok_and(|count| count == 0),
        Err(e) if e.raw_os_error() == Some(libc::ESRCH) => true,
        Err(_) => false,
    }
}
pub(crate) fn completion_evidence() -> &'static str {
    "herder_worker_waitpid_launchd_coalition"
}
pub(crate) fn empty_scope_evidence() -> &'static str {
    "owned_launchd_coalition_empty"
}
