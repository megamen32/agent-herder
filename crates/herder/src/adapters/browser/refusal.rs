use super::BrowserSubmitError;
use crate::{adapters::cdp::CdpError, application::completion::ParentSinkError};

/// Pure: the bridge refusal as a CDP error. A refusal that names its retry is a profile cooldown
/// (the bridge keeps `retry_after_ms` only for cooldown codes); every other refusal keeps its kind.
/// Pure: the bridge refused because another holder has a live lease of the tab (no `force`). That is a busy tab, not a
/// failure of the chat: the caller answers from events or says "busy".
pub(super) fn is_leased(error: &ParentSinkError) -> bool {
    error.code == "browser_chat_tool_error" && error.message == "TAB_LEASED"
}

/// Pure: the bridge says the lease of the command is not the tab's current one (released, replaced or expired). The tab is
/// claimed again and the command repeated once. The command may have run all the same (live 30.12: a paste ran, and
/// `LEASE_LOST` came 66 ms later), so a script with an effect must know its own repeat: `literal::PASTE`, the witness of a click.
pub(super) fn is_lease_lost(error: &ParentSinkError) -> bool {
    error.code == "browser_chat_tool_error" && matches!(error.message.as_str(), "LEASE_REQUIRED" | "LEASE_EXPIRED" | "LEASE_INVALID" | "LEASE_LOST")
}

/// Pure: the native-diag line for a refusal of the bridge, with the code and the message as they came (bridge codes and
/// fixed texts only, cut to 160 printable characters; never a chat).
pub(super) fn refusal_line(tool: &str, error: &ParentSinkError) -> String {
    let text: String = error.message.chars().filter(|c| !c.is_control()).take(160).collect();
    format!("chatgpt bridge refused tool={tool} kind={} message={text}", error.code)
}

/// Pure: the native-diag line for a call of the bridge that took 2 s or more, `None` for a quick one.
pub(super) fn slow_line(tool: &str, tab: Option<u64>, ms: u64, ok: bool) -> Option<String> {
    let tab = tab.map_or_else(String::new, |tab| format!(" tab={tab}"));
    (ms >= 2_000).then(|| format!("chatgpt bridge slow tool={tool}{tab} ms={ms} ok={ok}"))
}

#[test]
fn only_a_slow_bridge_call_is_logged() {
    for (tab, ms, ok, expected) in [
        (Some(7), 1_999, true, None),
        (Some(7), 2_000, true, Some("chatgpt bridge slow tool=browser_evaluate tab=7 ms=2000 ok=true")),
        (None, 20_004, false, Some("chatgpt bridge slow tool=browser_evaluate ms=20004 ok=false")),
    ] {
        assert_eq!(slow_line("browser_evaluate", tab, ms, ok).as_deref(), expected);
    }
}

/// Only an exact, pre-open refusal on browser_tabs:create proves that no tab was created.
pub(super) fn map_call_error(error: ParentSinkError, creating_tab: bool) -> CdpError {
    if creating_tab && error.code == "browser_chat_tool_error"
        && error.message == "TAB_LIMIT_REACHED" && error.retry_after_ms.is_none()
        && error.retry_at.is_none()
    {
        CdpError::TabLimitReached
    } else {
        map_mcp_error(error)
    }
}

#[test]
fn the_bridge_tab_cap_is_proven_only_for_a_create_call() {
    for (creating, code, message, retry, expected) in [
        (true, "browser_chat_tool_error", "TAB_LIMIT_REACHED", None, CdpError::TabLimitReached),
        (false, "browser_chat_tool_error", "TAB_LIMIT_REACHED", None, CdpError::Protocol),
        (true, "browser_chat_transport_unknown", "TAB_LIMIT_REACHED", None, CdpError::OutcomeUnknown { request_id: 0 }),
        (true, "browser_chat_tool_error", "TAB_LIMIT_REACHED_EXTRA", None, CdpError::Protocol),
        (true, "browser_chat_tool_error", "TAB_LIMIT_REACHED", Some(1000), CdpError::RateLimited { retry_after_ms: 1000 }),
    ] {
        let error = ParentSinkError { code, message: message.into(), retry_at: None, retry_after_ms: retry };
        assert_eq!(map_call_error(error, creating), expected);
    }
}

pub(super) fn map_mcp_error(error: ParentSinkError) -> CdpError {
    if let Some(retry_after_ms) = error.retry_after_ms {
        return CdpError::RateLimited { retry_after_ms };
    }
    match (error.code, error.message.as_str()) {
        ("browser_chat_tool_error", "TAB_NOT_FOUND") => CdpError::TabNotFound,
        ("browser_chat_tool_error", "ROUTE_MISMATCH") => CdpError::InvalidIdentity,
        ("browser_chat_transport_unknown" | "browser_chat_timeout", _) => {
            CdpError::OutcomeUnknown { request_id: 0 }
        }
        ("browser_chat_unreachable", _) => CdpError::Connect,
        _ => CdpError::Protocol,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Scope,
    Page,
    Composer,
    Editor,
    Draft,
    ForeignDraft,
    ForeignDraftAttachments,
    ForeignDraftSaveFailed,
    ForeignDraftCancelled,
    ForeignDraftConfirmationPending,
    ForeignDraftConfirmationUnavailable,
    Attachments,
    DotAttachmentCaption,
    DotTaskAttachments,
    Attempt,
    Mode,
    Recovery,
    Context,
    Baseline,
    Fill,
    Click,
    /// No tab could take the send: the profile is full of tabs herder may not close.
    TabCapacity,
    /// The tab found is not the chat's (identity or route mismatch).
    TabIdentity,
    /// The site answered the message with a refusal of its own (a limit, a mute): it took nothing.
    Site,
}

impl Refusal {
    pub(crate) fn composer(blocker: Option<&str>) -> Self {
        match blocker {
            Some("editor_unavailable") => Self::Editor,
            Some("draft_present") => Self::Draft,
            Some("draft_foreign") => Self::ForeignDraft,
            Some("draft_foreign_attachments") => Self::ForeignDraftAttachments,
            Some("attachments_pending") => Self::Attachments,
            Some("attempt_pending") => Self::Attempt,
            Some("mode_unavailable") => Self::Mode,
            Some("recovery_changed") => Self::Recovery,
            Some("context_changed") => Self::Context,
            _ => Self::Composer,
        }
    }
}

impl BrowserSubmitError {
    pub(super) fn refusal_reason(self) -> Option<&'static str> {
        use Refusal::*;
        match self {
            Self::Unknown => None,
            Self::BeforeSend => Some("browser_before_send"),
            Self::Refused(stage) => Some(match stage {
                Scope => "browser_scope_check_failed",
                Page => "browser_page_unavailable",
                Composer => "chatgpt_composer_preflight",
                Editor => "chatgpt_editor_unavailable",
                Draft => "chatgpt_draft_present",
                ForeignDraft => "chatgpt_draft_foreign",
                ForeignDraftAttachments => "chatgpt_draft_foreign_attachments",
                ForeignDraftSaveFailed => "chatgpt_foreign_draft_save_failed",
                ForeignDraftCancelled => "chatgpt_foreign_draft_cancelled",
                ForeignDraftConfirmationPending => "chatgpt_foreign_draft_confirmation_pending",
                ForeignDraftConfirmationUnavailable => {
                    "chatgpt_foreign_draft_confirmation_unavailable"
                }
                Attachments => "chatgpt_attachments_pending",
                DotAttachmentCaption => "chatgpt_dot_attachment_requires_text",
                DotTaskAttachments => "chatgpt_dot_task_attachments_unsupported",
                Attempt => "chatgpt_attempt_pending",
                Mode => "chatgpt_mode_unavailable",
                Recovery => "chatgpt_recovery_changed",
                Context => "chatgpt_context_changed",
                Baseline => "chatgpt_baseline_unavailable",
                Fill => "chatgpt_fill_refused",
                Click => "chatgpt_click_refused",
                TabCapacity => "browser_tab_capacity",
                TabIdentity => "browser_tab_identity",
                Site => "browser_site_refused",
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_bridge_refusal_line_keeps_the_real_code_and_text_cut_and_clean() {
        let error = crate::application::completion::ParentSinkError { code: "browser_chat_tool_error", retry_at: None, retry_after_ms: None, message: format!("PROFILE_GATED\n{}", "x".repeat(300)) };
        let line = super::refusal_line("browser_tab_claim", &error);
        assert!(line.starts_with("chatgpt bridge refused tool=browser_tab_claim kind=browser_chat_tool_error message=PROFILE_GATEDxxx"));
        assert!(!line.contains('\n') && line.len() < 260);
    }
    #[test]
    fn table_a_lost_lease_is_told_from_the_other_refusals() {
        let refusal = |code: &'static str, message: &str| super::ParentSinkError { code, retry_at: None, retry_after_ms: None, message: message.into() };
        for (error, expected) in [
            (refusal("browser_chat_tool_error", "LEASE_REQUIRED"), true),
            (refusal("browser_chat_tool_error", "LEASE_EXPIRED"), true),
            (refusal("browser_chat_tool_error", "LEASE_INVALID"), true),
            (refusal("browser_chat_tool_error", "TAB_LEASED"), false),
            (refusal("browser_chat_timeout", "LEASE_REQUIRED"), false),
        ] {
            assert_eq!(super::is_lease_lost(&error), expected, "{error:?}");
        }
    }

    #[test]
    fn only_a_refusal_for_another_holders_live_lease_is_a_busy_tab() {
        let refusal = |code: &'static str, message: &str| super::ParentSinkError { code, retry_at: None, retry_after_ms: None, message: message.into() };
        assert!(super::is_leased(&refusal("browser_chat_tool_error", "TAB_LEASED")));
        assert!(!super::is_leased(&refusal("browser_chat_tool_error", "TAB_NOT_FOUND")));
        assert!(!super::is_leased(&refusal("browser_chat_timeout", "TAB_LEASED")));
    }

    #[test]
    fn owner_cooldown_keeps_its_named_retry_and_no_other_refusal_does() {
        use super::{CdpError, ParentSinkError, map_mcp_error};
        let refusal = |code: &'static str, message: &str, retry_after_ms: Option<u64>| ParentSinkError {
            code,
            retry_at: None,
            retry_after_ms,
            message: message.into(),
        };
        for (error, expected) in [
            (
                refusal("browser_chat_tool_error", "owner_read_cooling_down", Some(240_000)),
                CdpError::RateLimited { retry_after_ms: 240_000 },
            ),
            (
                refusal("browser_chat_rpc_error", "rate limited", Some(5_000)),
                CdpError::RateLimited { retry_after_ms: 5_000 },
            ),
            (
                refusal("browser_chat_tool_error", "owner_read_cooling_down", None),
                CdpError::Protocol,
            ),
            (
                refusal("browser_chat_tool_error", "TAB_NOT_FOUND", None),
                CdpError::TabNotFound,
            ),
            (
                refusal("browser_chat_unreachable", "connect refused", None),
                CdpError::Connect,
            ),
            (
                refusal("browser_chat_timeout", "timed out", None),
                CdpError::OutcomeUnknown { request_id: 0 },
            ),
        ] {
            let shown = format!("{error:?}");
            assert_eq!(map_mcp_error(error), expected, "{shown}");
        }
    }

    // Live 24.12: the window of the profile was closed, every tab was gone. The bridge answers a command to a gone tab with
    // Chrome's words, and the runner took that for an unknown refusal: its anchor was never replaced and no read opened a tab.
    #[test]
    fn a_command_to_a_gone_tab_is_a_lost_tab_like_a_claim_of_one() {
        use super::{CdpError, map_mcp_error};
        use crate::application::browser_chat_parent::tool_error;
        use serde_json::json;
        let gone = |code: &str, message: &str| map_mcp_error(tool_error(&json!({"error": {"code": code, "message": message}})));
        assert_eq!(gone("CHROME_ERROR", "No tab with id: 895859061."), CdpError::TabNotFound);
        assert_eq!(gone("TAB_NOT_FOUND", "The requested tab is not in this connected browser."), CdpError::TabNotFound);
        assert_eq!(gone("CHROME_ERROR", "Cannot access a chrome:// URL"), CdpError::Protocol);
    }

    #[test]
    fn tab_loss_is_only_a_structured_tool_error() {
        use super::{CdpError, ParentSinkError, map_mcp_error};
        for (code, message, expected) in [
            (
                "browser_chat_tool_error",
                "TAB_NOT_FOUND",
                CdpError::TabNotFound,
            ),
            (
                "browser_chat_rpc_error",
                "TAB_NOT_FOUND",
                CdpError::Protocol,
            ),
            (
                "browser_chat_tool_error",
                "ROUTE_MISMATCH",
                CdpError::InvalidIdentity,
            ),
        ] {
            assert_eq!(
                map_mcp_error(ParentSinkError {
                    code,
                    message: message.into(),
                    retry_at: None,
                    retry_after_ms: None,
                }),
                expected
            );
        }
    }
    use super::{BrowserSubmitError::*, Refusal::*};

    #[test]
    fn browser_refusal_only_projects_definite_failures() {
        for (error, expected) in [
            (BeforeSend, "browser_before_send"),
            (Refused(Scope), "browser_scope_check_failed"),
            (Refused(Page), "browser_page_unavailable"),
            (Refused(Composer), "chatgpt_composer_preflight"),
            (Refused(ForeignDraft), "chatgpt_draft_foreign"),
            (
                Refused(ForeignDraftSaveFailed),
                "chatgpt_foreign_draft_save_failed",
            ),
            (Refused(Baseline), "chatgpt_baseline_unavailable"),
            (Refused(Fill), "chatgpt_fill_refused"),
            (Refused(Click), "chatgpt_click_refused"),
        ] {
            assert_eq!(error.refusal_reason(), Some(expected));
            assert_eq!(crate::error::safe_refusal_reason(expected), Some(expected));
        }
        assert_eq!(Unknown.refusal_reason(), None);
        for blocker in [
            "editor_unavailable",
            "draft_present",
            "draft_foreign",
            "draft_foreign_attachments",
            "attachments_pending",
            "attempt_pending",
            "mode_unavailable",
            "recovery_changed",
            "context_changed",
        ] {
            let error = Refused(super::Refusal::composer(Some(blocker)));
            let code = error.refusal_reason().unwrap();
            assert_eq!(code, format!("chatgpt_{blocker}"));
            assert_eq!(crate::error::safe_refusal_reason(code), Some(code));
        }
        assert_eq!(super::Refusal::composer(Some("private text")), Composer);
        assert_eq!(super::Refusal::composer(None), Composer);
    }
}
