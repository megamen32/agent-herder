use super::*;

#[cfg(test)]
pub(super) fn check_restart(store: &DraftStore, id: &str, route: &str) {
    store.require_approval(id, "ticket-2", "other").unwrap();
    let (provider, dir, _guard) = store.directory(false).unwrap();
    let saved = read_record(&dir, provider, id).unwrap();
    assert_eq!(
        saved.chatgpt_attempt.unwrap().ticket,
        None,
        "older adapters must not recover a pending question"
    );
    assert_eq!(
        store
            .approval_draft(id)
            .unwrap()
            .chatgpt_attempt
            .unwrap()
            .ticket
            .as_deref(),
        Some("ticket-2")
    );
    store.require_approval(id, "ticket-2", "expected").unwrap();
    // The replacement question rolled back; the verified original candidate is visible again.
    store.require_approval(id, "ticket-2", "replacement").unwrap();
    store.require_approval(id, "ticket-2", "expected").unwrap();
    assert!(store.bind(id, route, "message", "tab-2").is_err());
    assert!(
        store
            .bind_checked(id, route, "message", "tab-2", Some("other"))
            .is_err()
    );
    for _ in 0..2 {
        store
            .bind_checked(id, route, "message", "tab-2", Some("expected"))
            .unwrap();
    }
    let clean = store.create("clean").unwrap().id;
    store.begin(&clean).unwrap();
    store
        .arm_chatgpt(&clean, "input-3", "text", "ticket-3", "tab-3", vec![])
        .unwrap();
    store.uncertain(&clean).unwrap();
    store
        .bind_checked(&clean, route, "message", "tab-3", None)
        .unwrap();
    assert!(
        !store.approval_pending(&clean).unwrap(),
        "a clean bind leaves no question"
    );
}

fn needs_update(
    state: DraftState,
    saved: Option<&str>,
    ticket: &str,
    previous: Option<&str>,
    digest: &str,
) -> io::Result<bool> {
    if state != DraftState::Uncertain || saved != Some(ticket) {
        return Err(conflict());
    }
    Ok(previous != Some(digest))
}

#[test]
fn only_the_same_uncertain_attempt_can_update_the_question() {
    use DraftState::*;
    assert!(needs_update(Admitted, Some("t"), "t", None, "a").is_err());
    assert!(needs_update(Uncertain, Some("x"), "t", None, "a").is_err());
    for (old, changed) in [(None, true), (Some("a"), false), (Some("b"), true)] {
        assert_eq!(
            needs_update(Uncertain, Some("t"), "t", old, "a").unwrap(),
            changed
        );
    }
}

impl DraftStore {
    // Older adapters only recover attempts with a ticket. Keep it private to the
    // approval path while a question is pending, including across rollback.
    pub(in crate::adapters::browser) fn approval_draft(&self, id: &str) -> io::Result<Draft> {
        let (provider, dir, guard) = self.directory(false)?;
        guard.lock_shared()?;
        let mut record = read_record(&dir, provider, id)?;
        if let Some(attempt) = record.chatgpt_attempt.as_mut()
            && attempt.ticket.is_none()
            && record.extra.contains_key("bindingApproval")
        {
            attempt.ticket = record
                .extra
                .get("approvalTicket")
                .and_then(|v| v.as_str())
                .filter(|v| valid_route(v))
                .map(str::to_owned);
        }
        Ok(record.into_draft(
            provider,
            &self.target_binding,
            self.legacy_target_binding.as_deref(),
        ))
    }
    /// A question already shown to the owner keeps the decision with the owner.
    pub(in crate::adapters::browser) fn approval_pending(&self, id: &str) -> io::Result<bool> {
        let (provider, dir, guard) = self.directory(false)?;
        guard.lock_shared()?;
        let record = read_record(&dir, provider, id)?;
        Ok(record.extra.contains_key("bindingApproval"))
    }
    // Once a candidate is shown, late receipt recovery cannot silently override the answer.
    pub(in crate::adapters::browser) fn require_approval(
        &self,
        id: &str,
        ticket: &str,
        digest: &str,
    ) -> io::Result<()> {
        let (provider, dir, guard) = self.directory(false)?;
        guard.lock()?;
        let mut record = read_record(&dir, provider, id)?;
        if !needs_update(
            record.state,
            record.chatgpt_attempt.as_ref().and_then(|a| {
                a.ticket
                    .as_deref()
                    .or_else(|| record.extra.get("approvalTicket")?.as_str())
            }),
            ticket,
            record.extra.get("bindingApproval").and_then(|v| v.as_str()),
            digest,
        )? {
            return Ok(());
        }
        record.chatgpt_attempt.as_mut().ok_or_else(conflict)?.ticket = None;
        record.extra.insert("approvalTicket".into(), ticket.into());
        record.extra.insert("bindingApproval".into(), digest.into());
        save(&dir, &guard, &record)
    }
}
