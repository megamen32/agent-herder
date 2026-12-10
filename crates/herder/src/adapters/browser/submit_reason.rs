//! Closed diagnostics for requests proven not to have reached a provider send.
/// A refusal never carries native error text, account data, prompts or filenames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BrowserSubmitReason(&'static str);

impl BrowserSubmitReason {
    pub fn parse(value: &str) -> Option<Self> {
        const CODES: &[&str] = &[
            "native_adapter_refused",
            "browser_page_create",
            "browser_attempt_persistence",
            "browser_deadline_before_arm",
            "browser_recovery_unsupported",
            "browser_session_invalid",
            "browser_scope_mismatch",
            "browser_scope_unavailable",
            "browser_draft_unavailable",
            "browser_recovery_draft",
            "browser_writer_unavailable",
            "chatgpt_invalid_input",
            "chatgpt_attachments_invalid",
            "chatgpt_route_unavailable",
            "chatgpt_recovery_refused",
            "chatgpt_baseline_unavailable",
            "chatgpt_baseline_invalid",
            "chatgpt_fill_unavailable",
            "chatgpt_click_refused",
            "chatgpt_click_origin_mismatch",
            "chatgpt_click_account_mismatch",
            "chatgpt_open_editor_unavailable",
            "chatgpt_open_attachments_pending",
            "chatgpt_open_unsettled",
            "chatgpt_baseline_editor_unavailable",
            "chatgpt_baseline_draft_not_empty",
            "chatgpt_baseline_attachments_pending",
            "chatgpt_baseline_unsettled",
            "chatgpt_baseline_mode_unavailable",
            "chatgpt_baseline_recovery_mismatch",
            "chatgpt_baseline_state_changed",
            "chatgpt_baseline_navigation_unavailable",
            "chatgpt_fill_not_prepared",
            "chatgpt_fill_draft_not_empty",
            "chatgpt_fill_attachments_pending",
            "chatgpt_fill_picker_unavailable",
            "chatgpt_fill_focus_changed",
            "chatgpt_fill_input_not_accepted",
            "chatgpt_fill_draft_mismatch",
            "chatgpt_fill_state_changed",
            "chatgpt_fill_not_ready",
            "chatgpt_click_recovery_mismatch",
            "chatgpt_click_not_prepared",
            "chatgpt_click_not_ready",
            "chatgpt_click_draft_mismatch",
            "chatgpt_click_mode_changed",
            "chatgpt_click_attachments_changed",
            "chatgpt_baseline_provider_400",
            "chatgpt_baseline_provider_401",
            "chatgpt_baseline_provider_403",
            "chatgpt_baseline_provider_404",
            "chatgpt_baseline_provider_405",
            "chatgpt_baseline_provider_408",
            "chatgpt_baseline_provider_409",
            "chatgpt_baseline_provider_413",
            "chatgpt_baseline_provider_422",
            "chatgpt_baseline_provider_429",
            "chatgpt_baseline_provider_500",
            "chatgpt_baseline_provider_502",
            "chatgpt_baseline_provider_503",
            "chatgpt_baseline_provider_504",
            "chatgpt_baseline_provider_other",
            "chatgpt_baseline_origin_mismatch",
            "chatgpt_baseline_account_mismatch",
            "chatgpt_fill_provider_400",
            "chatgpt_fill_provider_401",
            "chatgpt_fill_provider_403",
            "chatgpt_fill_provider_404",
            "chatgpt_fill_provider_405",
            "chatgpt_fill_provider_408",
            "chatgpt_fill_provider_409",
            "chatgpt_fill_provider_413",
            "chatgpt_fill_provider_422",
            "chatgpt_fill_provider_429",
            "chatgpt_fill_provider_500",
            "chatgpt_fill_provider_502",
            "chatgpt_fill_provider_503",
            "chatgpt_fill_provider_504",
            "chatgpt_fill_provider_other",
            "chatgpt_fill_origin_mismatch",
            "chatgpt_fill_account_mismatch",
            "chatgpt_click_provider_400",
            "chatgpt_click_provider_401",
            "chatgpt_click_provider_403",
            "chatgpt_click_provider_404",
            "chatgpt_click_provider_405",
            "chatgpt_click_provider_408",
            "chatgpt_click_provider_409",
            "chatgpt_click_provider_413",
            "chatgpt_click_provider_422",
            "chatgpt_click_provider_429",
            "chatgpt_click_provider_500",
            "chatgpt_click_provider_502",
            "chatgpt_click_provider_503",
            "chatgpt_click_provider_504",
            "chatgpt_click_provider_other",
            "chatgpt_click_unavailable",
        ];
        CODES.iter().copied().find(|code| *code == value).map(Self)
    }

    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

impl Default for BrowserSubmitReason {
    fn default() -> Self {
        Self("native_adapter_refused")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusal_reason_is_a_closed_code_without_native_details() {
        let known = BrowserSubmitReason::parse("chatgpt_baseline_draft_not_empty").unwrap();
        assert_eq!(known.as_str(), "chatgpt_baseline_draft_not_empty");
        for private in [
            "private prompt",
            "chatgpt_baseline_private-token",
            "",
            "provider: Bearer secret",
        ] {
            assert!(BrowserSubmitReason::parse(private).is_none());
        }
    }
}
