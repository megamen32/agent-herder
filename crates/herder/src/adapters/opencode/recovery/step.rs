use super::*;

pub(super) enum RecoveryStepInput<'a> {
    Input {
        valid_key: bool,
        message: &'a str,
        reserve: u8,
        route: &'a RecoveryRoute,
    },
    Before {
        boundary: &'a RecoveryBoundary,
        observed: Option<&'a Observation>,
    },
    BeforeModel {
        boundary: &'a RecoveryBoundary,
        before: &'a Observation,
        observed: Option<&'a Observation>,
    },
    BeforeAdmission {
        boundary: &'a RecoveryBoundary,
        before: &'a Observation,
        route: &'a RecoveryRoute,
        model: &'a str,
        switch: bool,
        observed: Option<&'a Observation>,
    },
    Permission {
        checkpoint: RecoveryCheckpoint,
        permitted: bool,
    },
    QuotaVerified {
        checkpoint: QuotaCheckpoint,
        confirmed: bool,
    },
    ModelAck {
        status: Option<u16>,
    },
    Budget {
        remaining: Duration,
    },
}

type RecoveryDecision = Result<(), RecoveryRefusal>;

pub(super) fn recovery_step(input: RecoveryStepInput<'_>) -> RecoveryDecision {
    let refusal = match input {
        RecoveryStepInput::Input {
            valid_key,
            message,
            reserve,
            route,
        } => {
            if !valid_key {
                Some(RecoveryRefusal::InvalidKey)
            } else if message.trim().is_empty()
                || message.len() > MAX_MESSAGE_BYTES
                || reserve > 100
            {
                Some(RecoveryRefusal::InvalidInput)
            } else if route
                .model
                .as_deref()
                .is_none_or(|model| !valid_model_component(model))
            {
                Some(RecoveryRefusal::ExactModelRequired)
            } else if !valid_model_component(&route.provider) {
                Some(RecoveryRefusal::InvalidRouteOrPermit)
            } else {
                None
            }
        }
        RecoveryStepInput::Before { boundary, observed } => observed
            .is_none_or(|value| value.boundary != *boundary)
            .then_some(RecoveryRefusal::BoundaryChanged),
        RecoveryStepInput::BeforeModel {
            boundary,
            before,
            observed,
        } => observed
            .is_none_or(|value| {
                value.boundary != *boundary
                    || value.model != before.model
                    || value.project_id != before.project_id
            })
            .then_some(RecoveryRefusal::BeforeModelChanged),
        RecoveryStepInput::BeforeAdmission {
            boundary,
            before,
            route,
            model,
            switch,
            observed,
        } => observed
            .is_none_or(|value| {
                value.boundary != *boundary
                    || value.idle_at != before.idle_at
                    || value.project_id != before.project_id
                    || value.model.provider != route.provider
                    || value.model.id != model
                    || (!switch && value.model != before.model)
            })
            .then_some(RecoveryRefusal::BeforeAdmissionChanged),
        RecoveryStepInput::Permission {
            checkpoint,
            permitted,
        } => (!permitted).then_some(match checkpoint {
            RecoveryCheckpoint::Initial => RecoveryRefusal::InvalidRouteOrPermit,
            RecoveryCheckpoint::Model => RecoveryRefusal::BeforeModelChanged,
            RecoveryCheckpoint::Admission => RecoveryRefusal::BeforeAdmissionChanged,
        }),
        RecoveryStepInput::QuotaVerified {
            checkpoint,
            confirmed,
        } => (!confirmed).then_some(match checkpoint {
            QuotaCheckpoint::Before => RecoveryRefusal::QuotaUnconfirmed,
            QuotaCheckpoint::AfterModel => RecoveryRefusal::QuotaBindingChanged,
        }),
        RecoveryStepInput::ModelAck { status } => {
            (status != Some(204)).then_some(RecoveryRefusal::ModelSelectionUnknown)
        }
        RecoveryStepInput::Budget { remaining } => remaining
            .is_zero()
            .then_some(RecoveryRefusal::BeforeAdmissionChanged),
    };
    refusal.map_or(Ok(()), Err)
}
