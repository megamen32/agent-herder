//! Recovery route selection: the pure decision over saved, fallback and quota inputs.
use super::*;
use super::autostart::{Autostart, QuotaPolicy};

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RecoveryRunner {
    #[default]
    Mcp,
    Service,
}

/// This profile binds the existing owner settings and the provider/model pairs
/// explicitly authorized for this workspace. It is never sourced from a prompt.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryProfile {
    pub autopilot_state_dir: PathBuf,
    pub legacy_handoff: Option<LegacyRecoveryHandoff>,
    #[serde(default)]
    pub runner: RecoveryRunner,
    #[serde(default)]
    pub(super) fallback_routes: Vec<FallbackRoute>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FallbackRoute {
    workspace: PathBuf,
    provider: String,
    model: String,
    omniroute: Option<OmniRouteQuota>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct OmniRouteQuota {
    pub(super) endpoint: String,
    pub(super) database: PathBuf,
    pub(super) account: String,
    pub(super) upstream_provider: String,
}

impl OmniRouteQuota {
    pub(super) fn available(&self, credential: &RecoveryCredential, model: &str, reserve: u8) -> Option<bool> {
        if credential.endpoint != self.endpoint {
            return None;
        }
        recovery_omniroute::available(
            &self.database,
            &credential.sha256,
            &self.upstream_provider,
            &self.account,
            model,
            reserve,
            chrono::DateTime::<chrono::Utc>::from(SystemTime::now()),
        )
    }
}

impl RecoveryProfile {
    pub fn valid_for(&self, harness: &str) -> bool {
        self.valid()
            && (crate::adapters::ahap_dispatch::manifest::caps(harness).scan_workspaces
                || self.runner == RecoveryRunner::Mcp
                    && self
                        .legacy_handoff
                        .as_ref()
                        .is_none_or(|h| !h.scans_workspaces()))
    }

    pub fn valid_for_browser(&self) -> bool {
        self.valid()
            && self.runner == RecoveryRunner::Mcp
            && self.fallback_routes.is_empty()
            && self
                .legacy_handoff
                .as_ref()
                .is_some_and(|handoff| handoff.cohort().is_some() && !handoff.scans_workspaces())
    }

    pub fn valid(&self) -> bool {
        self.autopilot_state_dir.is_absolute()
            && (self.runner == RecoveryRunner::Mcp || self.legacy_handoff.is_some())
            && self
                .legacy_handoff
                .as_ref()
                .is_none_or(LegacyRecoveryHandoff::valid)
            && self.fallback_routes.len() <= 16
            && self.fallback_routes.iter().all(|r| {
                r.workspace.is_absolute()
                    && route_id(&r.provider)
                    && route_id(&r.model)
                    && r.omniroute.as_ref().is_none_or(|router| {
                        r.provider != "openai"
                            && router.database.is_absolute()
                            && route_id(&router.account)
                            && route_id(&router.upstream_provider)
                    })
            })
            && self.fallback_routes.iter().enumerate().all(|(idx, route)| {
                !self.fallback_routes[..idx].iter().any(|prior| {
                    prior.workspace == route.workspace
                        && prior.provider == route.provider
                        && prior.model == route.model
                })
            })
    }

    pub(super) fn recovery_held(&self, harness: &str, native_id: &str) -> bool {
        self.legacy_handoff
            .as_ref()
            .is_some_and(|handoff| handoff.held(harness, native_id))
            || (crate::adapters::ahap_dispatch::manifest::caps(harness).notice_hold
                && notice_attempt_held(&self.autopilot_state_dir.join("sessions.json"), harness, native_id))
    }

    pub(super) fn automation_disarmed(&self, harness: &str, boundary: &RecoveryBoundary) -> bool {
        automation_disarm_held(&self.autopilot_state_dir, harness, Path::new(&boundary.cwd))
            || boundary.ancestors.iter().any(|ancestor| {
                automation_disarm_held(&self.autopilot_state_dir, harness, Path::new(&ancestor.cwd))
                    || self.legacy_handoff.as_ref().is_some_and(|handoff| {
                        handoff.held(harness, &ancestor.address.native_session_id)
                    })
            })
    }

    pub(super) fn owns_target(
        &self,
        harness: &str,
        address: &SessionAddress,
        boundary: &RecoveryBoundary,
    ) -> bool {
        self.legacy_handoff.as_ref().is_none_or(|h| {
            h.owns_boundary(
                harness,
                &address.native_session_id,
                &boundary.cwd,
                &boundary.provider,
            )
        })
    }

    pub(super) fn owns_ancestors(
        &self,
        harness: &str,
        address: &SessionAddress,
        boundary: &RecoveryBoundary,
    ) -> bool {
        self.legacy_handoff.as_ref().is_none_or(|h| {
            boundary.ancestors.iter().all(|a| {
                a.address.instance == address.instance
                    && h.owns_ancestor(harness, &a.address, &a.cwd)
            })
        })
    }

    pub(super) fn router(&self, provider: &str, model: Option<&str>, cwd: &str) -> Option<&OmniRouteQuota> {
        let model = model?;
        self.fallback_routes
            .iter()
            .find(|route| {
                route.provider == provider
                    && route.model == model
                    && route.workspace == Path::new(cwd)
            })?
            .omniroute
            .as_ref()
    }

    pub(super) fn quota(
        &self,
        native: &dyn RecoveryControl,
        provider: &str,
        model: Option<&str>,
        cwd: &str,
        reserve: u8,
    ) -> Option<bool> {
        if let Some(router) = self.router(provider, model, cwd) {
            let model = model?;
            let credential = native.credential(provider, model, cwd)?;
            return router.available(&credential, model, reserve);
        }
        native.quota(provider, cwd, reserve)
    }
}

pub(in crate::application::scoped_stop) fn route_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-/:$".contains(&b))
}

pub(super) fn select_route(
    profile: &RecoveryProfile,
    settings: &Autostart,
    quota_policy: &QuotaPolicy,
    target: &SessionAddress,
    boundary: &RecoveryBoundary,
    native: &dyn RecoveryControl,
    stage: RecoveryStage,
) -> Option<RecoveryRoute> {
    select_route_observed(profile, settings, quota_policy, target, boundary, native, stage).0
}

/// Return the existing route decision and whether the scanner explicitly
/// remains waiting on a confirmed exhausted saved route.
pub(super) fn select_route_observed(
    profile: &RecoveryProfile,
    settings: &Autostart,
    quota_policy: &QuotaPolicy,
    target: &SessionAddress,
    boundary: &RecoveryBoundary,
    native: &dyn RecoveryControl,
    stage: RecoveryStage,
) -> (Option<RecoveryRoute>, bool) {
    let (wait, _) = settings.quota_options(native.harness(), &target.native_session_id);
    let reserve = 0; // Only exhaustion affects admission.
    let saved = RecoveryRoute {
        provider: boundary.provider.clone(),
        model: boundary.model.clone(),
    };
    if boundary.failure == RecoveryFailure::Overloaded {
        return ((native.same_route_retry(target, boundary) == SameRouteRetry::Ready)
            .then_some(saved), false);
    }
    let find_alternate = || {
        profile.fallback_routes.iter().find_map(|route| {
            let candidate = RecoveryRoute {
                provider: route.provider.clone(),
                model: Some(route.model.clone()),
            };
            let supports = native.supports_alternate(target, boundary, &candidate);
            let quota = profile.quota(
                native,
                &route.provider,
                Some(&route.model),
                &boundary.cwd,
                reserve,
            );
            (candidate != saved
                && route.workspace == Path::new(&boundary.cwd)
                && supports
                && quota != Some(false))
            .then_some(candidate)
        })
    };
    let alternate = find_alternate();
    let from_quota_failure = boundary.failure == RecoveryFailure::Quota;
    let throttled = boundary.failure == RecoveryFailure::Throttled;
    let same_route_retry = throttled.then(|| native.same_route_retry(target, boundary));
    let primary = if from_quota_failure || throttled || quota_policy.enabled {
        profile.quota(
            native,
            &saved.provider,
            saved.model.as_deref(),
            &boundary.cwd,
            reserve,
        )
    } else {
        Some(true)
    };
    // The native turn itself positively reported exhaustion. An unknown
    // observation cannot establish that the exhausted route has reset.
    // A different authorized route still fails open on missing telemetry.
    if from_quota_failure && primary != Some(true) {
        let waiting = wait && primary == Some(false) && alternate.is_none();
        return (alternate, waiting);
    }
    if stage == RecoveryStage::Fallback {
        if alternate.is_none() && native.same_route_retry(target, boundary) == SameRouteRetry::Hold
        {
            // Browser adapters expose no provider-switch capability and hold
            // their own retry policy. Do not synthesize a fallback delivery.
            return (None, false);
        }
        return (Some(alternate.unwrap_or(saved)), false);
    }

    if primary == Some(false) {
        // A known exhausted primary route skips an unusable same-route probe
        // and uses a permitted alternate immediately. If none exists, the
        // caller keeps the boundary pending until a later quota check passes.
        return (alternate, false);
    }
    let allowed = if from_quota_failure {
        wait && primary == Some(true)
    } else if throttled {
        match native.same_route_retry(target, boundary) {
            SameRouteRetry::Hold => false,
            SameRouteRetry::UseQuotaPolicy => primary.unwrap_or(true),
            SameRouteRetry::Ready => primary.unwrap_or(true),
        }
    } else {
        // Any error, including an unclassified one, gets its first retry.
        primary.unwrap_or(true)
    };
    if same_route_retry == Some(SameRouteRetry::UseQuotaPolicy) {
        // A typed capacity response means the saved model is unavailable even
        // when its account still has quota; use a permitted, non-exhausted
        // route before retrying the same model.
        return (alternate.or_else(|| allowed.then_some(saved)), false);
    }
    (allowed.then_some(saved), false)
}
