use super::*;


// ---------------------------------------------------------------- effects

/// One MCP `tools/call` against bezbrowser.
pub trait BrowserMcp {
    /// Whether an optional long read may coexist with foreground native calls.
    fn supports_parallel_calls(&self) -> bool {
        true
    }

    fn call(&self, tool: &str, args: Value) -> Result<Value, ParentSinkError>;
}

pub(super) const FRESH_TAB_POLLS: usize = 40;
pub(super) const FRESH_TAB_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Types `message` into the routed chat and presses Enter, always in
/// Herder's own background tab: the remembered one, or a new inactive tab
/// that stays open for the next delivery. The tab the owner works in is never
/// claimed, typed into or activated. Returns the tab to remember with the
/// outcome, so a failed send does not open another tab next time.
pub fn deliver(
    mcp: &impl BrowserMcp,
    route: &ChatRoute,
    session: &str,
    message: &str,
    remembered: Option<u64>,
    pause: &impl Fn(Duration),
) -> (Option<u64>, Result<Value, ParentSinkError>) {
    let selector = composer_selector(route);
    let lease = match open_own_tab(mcp, route, remembered, &selector, pause) {
        Ok(lease) => lease,
        Err((tab, error)) => return (tab, Err(before_send(error))),
    };
    let outcome = attempt(mcp, &lease, &selector, message, pause);
    let _ = mcp.call("browser_tab_release", lease_args(&lease));
    (
        Some(lease.tab_id),
        outcome.map(|()| receipt(session, &lease)),
    )
}

/// A failure before any keystroke reached the composer: nothing can have been
/// sent, so the outbox may retry it. A failure from the first keystroke on
/// stays unknown, because the message may already be in the chat.
pub fn before_send(error: ParentSinkError) -> ParentSinkError {
    ParentSinkError {
        code: "cloud_sender_unreachable",
        retry_at: None,
        retry_after_ms: None,
        message: format!("{} before send", error.code),
    }
}

pub(super) type OpenFailure = (Option<u64>, ParentSinkError);

pub(super) fn open_own_tab(
    mcp: &impl BrowserMcp,
    route: &ChatRoute,
    remembered: Option<u64>,
    selector: &str,
    pause: &impl Fn(Duration),
) -> Result<Lease, OpenFailure> {
    let tabs = mcp
        .call(
            "browser_tabs",
            json!({"action": "list", "browserId": route.browser_id}),
        )
        .map_err(|error| (remembered, error))?;
    let decision = dedicated_tab(&tabs, route, remembered);
    let chosen = match decision {
        TabDecision::UseTab(id) | TabDecision::ReclaimTab(id) => Some(id),
        TabDecision::Ambiguous(ids) => {
            crate::qlog!("herder: multiple owned browser chat tabs {ids:?}; using lowest id");
            pick_ambiguous(&ids)
        }
        TabDecision::CreateTab => None,
    };
    if let Some(tab_id) = chosen {
        let owner = tab_owner(route);
        let mut args = json!({"browserId": route.browser_id, "tabId": tab_id,
                       "owner": owner, "ttlMs": CLAIM_TTL_MS});
        if let Some(lease_id) = existing_lease_id(&tabs, tab_id, &owner) {
            args["leaseId"] = json!(lease_id);
        }
        let claim = mcp
            .call("browser_tab_claim", args)
            .map_err(|error| (Some(tab_id), error))?;
        let lease = lease_from_claim(&claim, &route.browser_id, tab_id)
            .map_err(|error| (Some(tab_id), error))?;
        // Chrome may have discarded or be reloading a background tab.
        return match wait_for_composer(mcp, &lease, selector, pause) {
            Ok(()) => Ok(lease),
            Err(error) => {
                let _ = mcp.call("browser_tab_release", lease_args(&lease));
                Err((Some(tab_id), error))
            }
        };
    }
    let created = mcp
        .call(
            "browser_tabs",
            json!({"action": "create", "browserId": route.browser_id, "url": route.url_prefix,
                   "active": false, "owner": tab_owner(route), "ttlMs": CLAIM_TTL_MS}),
        )
        .map_err(|error| (None, error))?;
    let lease = created_lease(&created, &route.browser_id).ok_or((
        None,
        ParentSinkError::unknown("browser_chat_tab_create_failed"),
    ))?;
    match wait_for_composer(mcp, &lease, selector, pause) {
        Ok(()) => Ok(lease),
        Err(error) => {
            let _ = mcp.call("browser_tab_release", lease_args(&lease));
            Err((Some(lease.tab_id), error))
        }
    }
}

pub(super) fn probe(
    mcp: &impl BrowserMcp,
    lease: &Lease,
    selector: &str,
) -> Result<Composer, ParentSinkError> {
    let mut args = lease_args(lease);
    args["expression"] = json!(composer_probe(selector));
    mcp.call("browser_evaluate", args)
        .map(|value| read_composer(&value))
}

pub(super) fn wait_for_composer(
    mcp: &impl BrowserMcp,
    lease: &Lease,
    selector: &str,
    pause: &impl Fn(Duration),
) -> Result<(), ParentSinkError> {
    for _ in 0..FRESH_TAB_POLLS {
        if probe(mcp, lease, selector)? != Composer::Missing {
            return Ok(());
        }
        pause(FRESH_TAB_POLL_INTERVAL);
    }
    Err(ParentSinkError::unknown("browser_chat_composer_missing"))
}

pub(super) fn attempt(
    mcp: &impl BrowserMcp,
    lease: &Lease,
    selector: &str,
    message: &str,
    pause: &impl Fn(Duration),
) -> Result<(), ParentSinkError> {
    match plan(probe(mcp, lease, selector).map_err(before_send)?) {
        Plan::Send => send(mcp, lease, selector, message, pause),
        Plan::Fail(code) => Err(before_send(ParentSinkError::unknown(code))),
        Plan::PreserveDraft(draft) => {
            let mut clear = lease_args(lease);
            clear["selector"] = json!(selector);
            clear["text"] = json!("");
            clear["clear"] = json!(true);
            mcp.call("browser_type", clear).map_err(before_send)?;
            if probe(mcp, lease, selector).map_err(before_send)? != Composer::Empty {
                return Err(before_send(ParentSinkError::unknown(
                    "browser_chat_composer_busy",
                )));
            }
            let sent = send(mcp, lease, selector, message, pause);
            // The draft goes back even when the send is unconfirmed.
            press(mcp, lease, selector, &typing(&draft))?;
            sent
        }
    }
}

pub(super) fn press(
    mcp: &impl BrowserMcp,
    lease: &Lease,
    selector: &str,
    strokes: &[Keystroke],
) -> Result<(), ParentSinkError> {
    let mut selector_used = false;
    for stroke in strokes {
        if *stroke == Keystroke::Send {
            let mut args = lease_args(lease);
            args["expression"] = json!(composer_focus(selector));
            mcp.call("browser_evaluate", args)?;
        }
        let first_type = matches!(stroke, Keystroke::Type(_)) && !selector_used;
        selector_used |= first_type;
        let (tool, args) = keystroke_call(lease, stroke, first_type.then_some(selector));
        mcp.call(tool, args)?;
    }
    Ok(())
}

pub(super) fn send(
    mcp: &impl BrowserMcp,
    lease: &Lease,
    selector: &str,
    message: &str,
    pause: &impl Fn(Duration),
) -> Result<(), ParentSinkError> {
    press(mcp, lease, selector, &keystrokes(message))?;
    for _ in 0..SENT_POLLS {
        if probe(mcp, lease, selector)? == Composer::Empty {
            return Ok(());
        }
        pause(SENT_POLL_INTERVAL);
    }
    Err(ParentSinkError::unknown("browser_chat_send_unconfirmed"))
}
