use super::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RecoveryRefusal {
    InvalidKey,
    InvalidInput,
    ExactModelRequired,
    InvalidRouteOrPermit,
    BoundaryChanged,
    QuotaUnconfirmed,
    BeforeModelChanged,
    ModelSelectionUnknown,
    QuotaBindingChanged,
    BeforeAdmissionChanged,
}

impl From<RecoveryRefusal> for SubmitError {
    fn from(value: RecoveryRefusal) -> Self {
        match value {
            RecoveryRefusal::InvalidKey => {
                definitely_not_sent("invalid OpenCode recovery request key")
            }
            RecoveryRefusal::InvalidInput => {
                definitely_not_sent("invalid OpenCode recovery input or reserve")
            }
            RecoveryRefusal::ExactModelRequired => {
                definitely_not_sent("OpenCode recovery requires an exact model")
            }
            RecoveryRefusal::InvalidRouteOrPermit => {
                definitely_not_sent("OpenCode recovery route or owner permit is invalid")
            }
            RecoveryRefusal::BoundaryChanged => {
                definitely_not_sent("OpenCode recovery boundary is no longer current")
            }
            RecoveryRefusal::QuotaUnconfirmed => {
                definitely_not_sent("OpenCode recovery quota or credential is unconfirmed")
            }
            RecoveryRefusal::BeforeModelChanged => {
                definitely_not_sent("OpenCode recovery changed before model selection")
            }
            RecoveryRefusal::ModelSelectionUnknown => {
                outcome_unknown(None, "OpenCode model selection outcome is unknown")
            }
            RecoveryRefusal::QuotaBindingChanged => {
                definitely_not_sent("OpenCode quota binding changed after model selection")
            }
            RecoveryRefusal::BeforeAdmissionChanged => {
                definitely_not_sent("OpenCode recovery state changed before synthetic admission")
            }
        }
    }
}
