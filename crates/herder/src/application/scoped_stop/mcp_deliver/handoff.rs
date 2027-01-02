use super::*;

pub(super) struct KeyBoundHandoff<'a, C> {
    pub(super) inner: &'a C,
    pub(super) registry: Option<&'a DeliveryKeyRegistry>,
    pub(super) principal: &'a str,
    pub(super) session: &'a str,
    pub(super) request_key: &'a str,
    pub(super) sender: Option<&'a catalog::DeliveryPeer>,
}
impl<C: BoundedNativeHandoff> BoundedNativeHandoff for KeyBoundHandoff<'_, C> {
    fn current_turn_settings(
        &self,
        address: &crate::domain::address::SessionAddress,
    ) -> Result<crate::domain::turn_settings::TurnSettings, SubmitError> {
        self.inner.current_turn_settings(address)
    }
    fn session_place(&self, address: &crate::domain::address::SessionAddress) -> crate::application::scoped_stop::SessionPlace {
        self.inner.session_place(address)
    }
    fn uses_opencode_model_ids(&self) -> bool { self.inner.uses_opencode_model_ids() }
    fn codex_turn_settings(&self) -> bool { self.inner.codex_turn_settings() }
    fn model_switch(&self) -> bool { self.inner.model_switch() }
    fn accepts_model_request(&self) -> bool { self.inner.accepts_model_request() }
    fn preferred_delivery_mode(&self) -> Option<SendMode> {
        self.inner.preferred_delivery_mode()
    }
    fn supports_attachments(&self) -> bool {
        self.inner.supports_attachments()
    }
    fn attachment_refusal_reason(&self) -> Option<&'static str> {
        self.inner.attachment_refusal_reason()
    }
    fn requires_attachment_caption(&self) -> bool {
        self.inner.requires_attachment_caption()
    }

    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.submit_bounded_payload(plan, message.into(), key)
    }

    fn submit_bounded_payload(
        &self,
        plan: DispatchPlan,
        payload: SendPayload<'_>,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        if DeliveryKeyRegistry::applies(self.request_key) {
            let binding = self.registry.and_then(|registry| {
                registry
                    .lookup(self.principal, self.session, &plan.target, self.request_key)
                    .ok()
                    .flatten()
            });
            let expected = dispatch_payload_binding_with_sender(&plan, payload, self.sender);
            if key.0 != self.request_key
                || binding.is_none_or(|binding| binding.payload_hash != expected)
            {
                return Err(SubmitError::DefinitelyNotSent {
                    reason: "canonical delivery key binding changed before native admission".into(),
                });
            }
        }
        self.inner.submit_bounded_payload(plan, payload, key)
    }
}
