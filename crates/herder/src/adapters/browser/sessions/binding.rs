use super::*;
use sha2::{Digest, Sha256};

#[derive(Debug, PartialEq)]
enum Plan {
    Observe,
    Replay,
    Ask,
    Bind,
    Conflict,
}

/// A clean candidate proves the attempt: our own ticket and click, the exact
/// rendered input, and a route produced by our own navigation (no foreign
/// navigation or outside send, unknown before the send). Bind it without a
/// question. Anything else still needs the owner's answer for that digest.
fn plan(state: DraftState, confirm: Option<&str>, digest: Option<&str>, clean: bool) -> Plan {
    use Plan::*;
    match (state, confirm, digest) {
        (DraftState::Uncertain, _, None) => Observe,
        (DraftState::Admitted, Some(_), None) => Replay,
        (DraftState::Uncertain, _, Some("unseen")) => Ask,
        (DraftState::Uncertain, _, Some(_)) if clean => Bind,
        (DraftState::Admitted | DraftState::Uncertain, Some(answer), Some(actual))
            if answer == actual =>
        {
            Bind
        }
        (DraftState::Uncertain, _, Some(_)) => Ask,
        _ => Conflict,
    }
}

#[test]
fn only_a_clean_candidate_binds_without_a_question() {
    use DraftState::*;
    use Plan::*;
    for (state, answer, digest, clean, expected) in [
        (Uncertain, None, None, false, Observe),
        (Admitted, Some("a"), None, false, Replay),
        (Uncertain, None, Some("a"), true, Bind),
        (Uncertain, Some("a"), Some("b"), true, Bind),
        (Uncertain, None, Some("a"), false, Ask),
        (Uncertain, Some("a"), Some("b"), false, Ask),
        (Uncertain, Some("a"), Some("a"), false, Bind),
        (Uncertain, None, Some("unseen"), true, Ask),
        (Uncertain, Some("unseen"), Some("unseen"), false, Ask),
        (Admitted, Some("a"), Some("b"), true, Conflict),
        (Admitted, None, Some("a"), true, Conflict),
        (Pending, None, None, false, Conflict),
        (Admitted, Some("a"), Some("a"), false, Bind),
    ] {
        assert_eq!(
            plan(state, answer, digest, clean),
            expected,
            "{state:?} {answer:?} {digest:?} {clean}"
        );
    }
}

/// A failed page read, or a readable page whose own send witness is intact but
/// shows no candidate yet, is left to receipt recovery where that transport can
/// recover an unbound draft. A foreign navigation or a lost witness cannot be
/// recovered: ask the owner.
fn unseen_needs_question(receipt_recovery: bool, recoverable: bool, pending: bool) -> bool {
    !receipt_recovery || !recoverable || pending
}

#[test]
fn only_a_recoverable_unseen_page_skips_the_question() {
    assert!(!unseen_needs_question(true, true, false));
    assert!(unseen_needs_question(true, false, false));
    // Only bezbrowser's receipt reader asks for recoverInputId; the extension
    // and direct CDP read plain history and would never bind the attempt.
    assert!(unseen_needs_question(false, true, false));
    assert!(unseen_needs_question(false, false, false));
    // A stored question has dropped the ticket, so recovery could not bind.
    assert!(unseen_needs_question(true, true, true));
}


/// A read may bind a send whose receipt never arrived only when the page proves it by itself:
/// a clean candidate (our ticket and click, no foreign navigation) for a draft nobody has asked
/// the owner about yet. Anything else stays as it was; reading never creates a question.
fn bind_without_question(state: DraftState, clean: bool, question_pending: bool) -> bool {
    plan(state, None, Some("candidate"), clean && !question_pending) == Plan::Bind
}

#[test]
fn only_a_clean_unasked_candidate_binds_on_read() {
    use DraftState::*;
    for (state, clean, pending, expected) in [
        (Uncertain, true, false, true),
        (Uncertain, true, true, false),
        (Uncertain, false, false, false),
        (Admitted, true, false, false),
        (Pending, true, false, false),
    ] {
        assert_eq!(bind_without_question(state, clean, pending), expected, "{state:?} {clean} {pending}");
    }
}

impl Sessions {
    /// One read of the page the attempt was sent from.
    async fn observe_candidate(
        &mut self,
        config: &Config,
        target: &str,
        ticket: &str,
        text: &str,
    ) -> Result<(Option<(String, String, bool)>, bool), RpcError> {
        let mut attached = None;
        let page = if self.anchor.target() == target {
            &mut self.anchor
        } else if let Some((_, page)) = self
            .writer
            .as_mut()
            .filter(|(_, page)| page.target() == target)
        {
            page
        } else {
            attached.insert(Page::attach(config, target).await?)
        };
        let Page::ChatGpt(reader) = page else {
            return Err(RpcError::Identity);
        };
        let result = reader.binding_candidate(ticket, text).await;
        if let Some(page) = attached {
            page.release().await;
        }
        result.map_err(|_| RpcError::Unavailable)
    }

    /// Reading an unbound draft whose send was left uncertain: bind it when the page shows its
    /// own clean candidate. Fail open: any doubt leaves the draft exactly as it was.
    pub(in crate::adapters::browser) async fn bind_if_clean(&mut self, config: &Config, key: &str) -> bool {
        let Ok(draft) = self.drafts.approval_draft(key) else { return false };
        let Some(a) = draft.chatgpt_attempt.as_ref() else { return false };
        let Some(ticket) = a.ticket.as_deref() else { return false };
        let pending = self.drafts.approval_pending(key).unwrap_or(true);
        let Ok((Some((route, message, clean)), _)) =
            self.observe_candidate(config, &a.target, ticket, &a.text).await
        else {
            // The sending tab shows no chat: look for one that opens with our text.
            return !pending && draft.state == DraftState::Uncertain && self.bind_by_text(config, key).await;
        };
        bind_without_question(draft.state, clean, pending)
            && valid_route(&route)
            && self.drafts.bind_checked(key, &route, &message, &a.target, None).is_ok()
    }
}

impl Sessions {
    /// The retry the readers use: at most one look per draft per `RETRY_EVERY_MS`.
    pub(in crate::adapters::browser) async fn retry_binding(&mut self, config: &Config, key: &str) -> bool {
        let now = chrono::Utc::now().timestamp_millis().max(0) as u64;
        super::text_binding::may_search(key, now) && self.bind_if_clean(config, key).await
    }

    /// Bind an unbound uncertain draft to the one new chat whose first message is its text.
    /// Fail open: no unique match, or any read failure, leaves the draft as it was.
    async fn bind_by_text(&mut self, config: &Config, key: &str) -> bool {
        use super::text_binding::{Pick, Reader, Tabs, find};
        let Ok(draft) = self.drafts.approval_draft(key) else { return false };
        let Some(a) = draft.chatgpt_attempt.as_ref() else { return false };
        // First what our own open tabs already show (no request), then the sidebar.
        if let Pick::One { route, message } = find(&mut Tabs::new(config), &a.boundary, &a.text).await
            && valid_route(&route)
            && self.drafts.bind_checked(key, &route, &message, &a.target, None).is_ok()
        {
            return true;
        }
        let Page::ChatGpt(reader) = &mut self.anchor else { return false };
        match find(&mut Reader(reader), &a.boundary, &a.text).await {
            Pick::One { route, message } => {
                valid_route(&route) && self.drafts.bind_checked(key, &route, &message, &a.target, None).is_ok()
            }
            Pick::Nothing | Pick::Ambiguous => false,
        }
    }
}

impl Sessions {
    pub(in crate::adapters::browser) async fn binding(
        &mut self,
        config: &Config,
        id: &str,
        p: &Value,
    ) -> Result<Value, RpcError> {
        let SessionId::Draft(key) = config.provider.parse_id(id)? else {
            return Err(RpcError::Invalid);
        };
        let draft = self.drafts.approval_draft(&key).map_err(stored_error)?;
        let a = draft
            .chatgpt_attempt
            .as_ref()
            .filter(|a| p["input"] == a.input)
            .ok_or(RpcError::Identity)?;
        let ticket = a.ticket.as_deref().ok_or(RpcError::Identity)?;
        let confirm = p["confirm"].as_str();
        let (route, message, clean) = match plan(draft.state, confirm, None, false) {
            Plan::Replay => (
                draft.remote_id.ok_or(RpcError::Identity)?,
                draft.first_message.ok_or(RpcError::Identity)?,
                false,
            ),
            Plan::Observe => {
                let observed = self.observe_candidate(config, &a.target, ticket, &a.text).await;
                let recoverable = observed.as_ref().map_or(true, |(_, intact)| *intact);
                let pending = self.drafts.approval_pending(&key).map_err(stored_error)?;
                match observed {
                    Ok((Some(candidate), _)) => candidate,
                    // A transiently unreadable page is not a reason to stop: where
                    // receipt recovery can bind an unbound draft, leave it unfenced.
                    _ if !unseen_needs_question(
                        config.extension.is_none() && config.bezbrowser.is_some(),
                        recoverable,
                        pending,
                    ) =>
                    {
                        return Ok(json!({"digest":"unseen","text":a.text,"recovery":true}));
                    }
                    _ => {
                        self.drafts
                            .require_approval(&key, ticket, "unseen")
                            .map_err(stored_error)?;
                        return Ok(json!({"digest":"unseen","text":a.text}));
                    }
                }
            }
            _ => return Err(RpcError::Invalid),
        };
        if !valid_route(&route) {
            return Err(RpcError::Invalid);
        }
        let digest: String = Sha256::digest(
            json!([id, a.input, ticket, a.target, route, message, a.text]).to_string(),
        )
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
        // Once the owner has been asked, only their answer for this digest binds.
        let pending = self.drafts.approval_pending(&key).map_err(stored_error)?;
        let bound = json!({"bound":true,"route":route,"message":message});
        // A clean candidate with no question binds in one locked transition:
        // bind_checked(None) fails if a question appeared meanwhile, and then
        // the owner keeps the decision. No question is recorded on success.
        if draft.state == DraftState::Uncertain
            && plan(draft.state, None, Some(&digest), clean && !pending) == Plan::Bind
            && self
                .drafts
                .bind_checked(&key, &route, &message, &a.target, None)
                .is_ok()
        {
            return Ok(bound);
        }
        // Keep the original ticket available to recovery. An uncertain route
        // must never silently become a confirmed destination.
        if config.extension.is_none() && !pending && confirm.is_none() {
            crate::application::human_request::escalation::warn("binding_receipt_recovery");
            return Ok(json!({"digest":digest,"recovery":true}));
        }
        // A failed question replacement can leave a different digest on disk.
        // Reconcile it with this observation before applying the scoped answer.
        if draft.state == DraftState::Uncertain {
            self.drafts
                .require_approval(&key, ticket, &digest)
                .map_err(stored_error)?;
        }
        let ask = json!({"route":route,"text":a.text,"digest":digest,"extension":config.extension.is_some()});
        // Past this point the question is recorded, so only the owner's answer binds.
        match plan(draft.state, confirm, Some(&digest), false) {
            Plan::Bind => (),
            Plan::Ask => return Ok(ask),
            _ => return Err(RpcError::Identity),
        }
        // The question is already recorded above; if binding fails, ask rather
        // than leave a fenced attempt with no question (fail open).
        Ok(
            match self
                .drafts
                .bind_checked(&key, &route, &message, &a.target, Some(&digest))
            {
                Ok(()) => bound,
                Err(_) if draft.state == DraftState::Uncertain => ask,
                Err(error) => return Err(stored_error(error)),
            },
        )
    }
}
