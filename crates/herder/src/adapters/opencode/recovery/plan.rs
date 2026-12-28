use super::*;

#[derive(Clone, Copy)]
pub(super) enum RecoveryCheckpoint {
    Initial,
    Model,
    Admission,
}

#[derive(Clone, Copy)]
pub(super) enum QuotaCheckpoint {
    Before,
    AfterModel,
}

#[derive(Debug, Eq, PartialEq)]
pub(super) struct RecoveryPlan {
    pub(super) switch: bool,
    pub(super) needs_quota: bool,
}

pub(super) fn recovery_plan(boundary: &RecoveryBoundary, route: &RecoveryRoute, model: &str) -> RecoveryPlan {
    let switch = route.provider != boundary.provider || Some(model) != boundary.model.as_deref();
    RecoveryPlan {
        switch,
        // Missing quota evidence alone does not gate an ordinary same-route delivery.
        needs_quota: switch || boundary.failure == RecoveryFailure::Quota,
    }
}
