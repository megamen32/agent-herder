//! An opt-in Notice Place ask has no ordinary delivery port. A trusted native
//! port invokes this boundary *after* its queue and final account/model choice.
use super::{catalog, ApplicationFuture, CallToolResult, WorkflowApplication};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

mod http;
pub use http::NoticePlaceAuthority;

pub(super) const DENIED: &str = "noticeplace_native_start_denied";
const PREFIX: &str = "step:native-np-repair-guarded-";
const MAX_GRANT_MS: u64 = 1_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Claim {
    pub job_id: String,
    /// An immutable locator for the exact incident/project/worker/claim/lease.
    /// It confers no authority without the host's authenticated worker principal.
    pub reference: String,
}

pub(super) fn required(key: &str) -> bool {
    key.split('/').any(|part| part.starts_with(PREFIX))
}

pub(super) fn claim(key: &str) -> Option<Claim> {
    let mut scopes = key.split('/').filter_map(|part| part.strip_prefix(PREFIX));
    let (name, _) = scopes.next()?.split_once('#')?;
    let (job_id, reference) = name.rsplit_once('-')?;
    (scopes.next().is_none()
        && job_id.starts_with("dlv_")
        && job_id.len() <= 100
        && job_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        && reference.len() == 32
        && reference
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
    .then(|| Claim {
        job_id: job_id.into(),
        reference: reference.into(),
    })
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Session {
    pub harness: String,
    pub id: String,
    pub base_url: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Route {
    pub instance: String,
    pub account: String,
    pub model: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
pub struct Binding {
    pub reference: String,
    pub session: Session,
    #[serde(flatten)]
    pub route: Route,
    pub invocation: String,
}

#[derive(Debug, Deserialize)]
pub struct Grant {
    pub verdict: String,
    pub job_id: String,
    pub binding: Binding,
    pub valid_for_ms: u64,
}

pub type GrantFuture<'a> = Pin<Box<dyn Future<Output = Option<Grant>> + Send + 'a>>;

/// Fixed-purpose, host-installed authority. No URL, command, principal or
/// authentication material comes from a recipe, queue entry, or model.
pub trait Authority: Send + Sync {
    fn check<'a>(&'a self, job_id: &'a str, binding: &'a Binding) -> GrantFuture<'a>;
}

/// A native port, not an AHAP send/queue shim. It may queue the turn, but may
/// execute a model invocation only in Boundary::invoke's one-shot closure.
/// Retries and tool loops use a new stable ordinal for each *new* invocation;
/// recovering the same invocation must reuse the same ordinal.
pub trait NativePort: Send + Sync {
    /// Prepare a named native session idempotently; must not start a model.
    fn prepare(&self, request: catalog::Request) -> ApplicationFuture<'_>;

    fn deliver<'a>(
        &'a self,
        request: catalog::Request,
        gate: &'a mut Boundary<'_>,
    ) -> ApplicationFuture<'a>;
}

pub struct Ports {
    pub authority: Arc<dyn Authority>,
    pub native: Arc<dyn NativePort>,
    /// Protected allowlist of exact compiled recipe digests, including any
    /// composed blocks. A name or an ask key alone cannot enter this port.
    pub recipe_digests: BTreeMap<String, String>,
    /// Trusted HTTPS session-link base for this composition.
    pub session_base_url: String,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Denied;

pub struct Boundary<'a> {
    authority: &'a dyn Authority,
    claim: Claim,
    session: Session,
    instance: &'a str,
    model: &'a str,
    delivery: &'a str,
    current: &'a (dyn Fn() -> bool + Sync),
    denied: bool,
    started: bool,
    used: BTreeSet<u32>,
    account: Option<String>,
}

fn allowed(grant: &Grant, job: &str, binding: &Binding, elapsed: Duration) -> bool {
    grant.verdict == "allowed"
        && grant.job_id == job
        && &grant.binding == binding
        && (1..=MAX_GRANT_MS).contains(&grant.valid_for_ms)
        && elapsed < Duration::from_millis(grant.valid_for_ms)
}

impl Boundary<'_> {
    /// `start_once` must synchronously cross the actual model-start boundary:
    /// no delayed send, provider retry, fallback or queue may hide inside it.
    /// An implementation can return a handle/future for completion of that start.
    pub async fn invoke<T>(
        &mut self,
        ordinal: u32,
        session: Session,
        route: Route,
        start_once: impl FnOnce() -> T,
    ) -> Result<T, Denied> {
        if !self.denied
            && session == self.session
            && route.instance == self.instance
            && route.model == self.model
            && route
                .account
                .split_once('/')
                .is_some_and(|(a, b)| !a.is_empty() && !b.is_empty())
            && self
                .account
                .as_ref()
                .is_none_or(|account| account == &route.account)
            && !self.used.contains(&ordinal)
            && (self.current)()
        {
            let binding = Binding {
                reference: self.claim.reference.clone(),
                session,
                route,
                invocation: format!(
                    "{:x}",
                    Sha256::digest(format!("{}:{ordinal}", self.delivery))
                ),
            };
            let started = Instant::now();
            let checked = tokio::time::timeout(
                Duration::from_millis(MAX_GRANT_MS),
                self.authority.check(&self.claim.job_id, &binding),
            )
            .await
            .ok()
            .flatten();
            if (self.current)()
                && checked.is_some_and(|grant| {
                    allowed(&grant, &self.claim.job_id, &binding, started.elapsed())
                })
            {
                self.used.insert(ordinal);
                self.account = Some(binding.route.account);
                self.started = true;
                return Ok(start_once());
            }
        }
        self.denied = true;
        Err(Denied)
    }
}

pub(super) enum Delivery {
    Denied,
    Started(Option<CallToolResult>),
}

pub(super) struct Target<'a> {
    pub claim: Claim,
    pub session_id: &'a str,
    pub instance: &'a str,
    pub model: &'a str,
    pub request_key: &'a str,
}

impl Ports {
    pub(super) fn trusts_recipe(&self, name: &str, source: &str) -> bool {
        matches!(name, "hand-out" | "np-repair")
            && self
                .recipe_digests
                .get(name)
                .is_some_and(|digest| digest == &recipe_digest(source))
    }

    pub(super) async fn deliver(
        &self,
        target: Target<'_>,
        current: &(dyn Fn() -> bool + Sync),
        request: catalog::Request,
    ) -> Delivery {
        let mut gate = Boundary {
            authority: self.authority.as_ref(),
            claim: target.claim,
            session: Session {
                harness: "opencode".into(),
                id: target.session_id.into(),
                base_url: self.session_base_url.trim_end_matches('/').into(),
            },
            instance: target.instance,
            model: target.model,
            delivery: target.request_key,
            current,
            started: false,
            used: BTreeSet::new(),
            account: None,
            denied: false,
        };
        let receipt = self.native.deliver(request, &mut gate).await;
        if gate.started {
            Delivery::Started(receipt)
        } else {
            Delivery::Denied
        }
    }
}

pub fn recipe_digest(compiled_source: &str) -> String {
    format!("{:x}", Sha256::digest(compiled_source.as_bytes()))
}

impl WorkflowApplication {
    /// No production composition installs these ports as part of this change.
    pub fn with_noticeplace_native(mut self, ports: Arc<Ports>) -> Self {
        self.noticeplace_native = Some(ports);
        self
    }
}

#[cfg(test)]
mod tests;
