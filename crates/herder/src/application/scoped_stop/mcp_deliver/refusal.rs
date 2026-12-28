/// A short, stable reason for a refused delivery, so a caller can tell an
/// unknown session from a stale snapshot without reading server logs.
pub(super) fn refusal_reason(error: &crate::application::target::TargetError) -> &'static str {
    use crate::application::target::TargetError as E;
    match error {
        E::Unauthorized => "refused:unauthorized",
        E::RegistryUnavailable => "refused:registry_unavailable",
        E::NotFound => "refused:session_not_found",
        E::InvalidAddress => "refused:invalid_address",
        E::WrongInstance => "refused:wrong_instance",
        E::CreateReceiptMismatch => "refused:create_receipt_mismatch",
        E::ReadUnavailable => "refused:native_read_unavailable",
        E::SnapshotMismatch => "refused:native_snapshot_mismatch",
        E::Decision(decision) => {
            use crate::domain::adapter::DecisionError as D;
            match decision {
                D::Stopped => "refused:session_stopped",
                D::UnsupportedMode(_) => "refused:mode_unsupported",
                D::SupportUnknown(_) => "refused:mode_support_unknown",
                D::Unavailable => "refused:session_unavailable",
                D::AvailabilityUnknown => "refused:availability_unknown",
                D::Denied => "refused:denied",
                D::AuthorizationUnknown => "refused:authorization_unknown",
                D::ActivityUnknown => "refused:activity_unknown",
                D::ModeRequiresBusy => "refused:mode_requires_busy",
                D::ModeRequiresIdle => "refused:mode_requires_idle",
                #[allow(unreachable_patterns)]
                _ => "refused:session_not_ready",
            }
        }
        E::AttachmentsUnsupported(_) => "refused:attachments_unsupported",
        E::InvalidAttachments(_) => "refused:invalid_attachments",
        E::Conflict => "refused:conflict",
        E::Busy => "refused:busy",
        E::Store => "refused:store",
    }
}
