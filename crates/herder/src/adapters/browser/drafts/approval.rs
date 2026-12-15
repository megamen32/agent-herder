use super::*;

#[cfg(test)]
pub(super) fn check_restart(store: &DraftStore, id: &str, route: &str) {
    store.require_approval(id, "ticket-2", "other").unwrap();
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
            record
                .chatgpt_attempt
                .as_ref()
                .and_then(|a| a.ticket.as_deref()),
            ticket,
            record.extra.get("bindingApproval").and_then(|v| v.as_str()),
            digest,
        )? {
            return Ok(());
        }
        record.extra.insert("bindingApproval".into(), digest.into());
        save(&dir, &guard, &record)
    }
}
