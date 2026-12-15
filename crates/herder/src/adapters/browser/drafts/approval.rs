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
        if record.state != DraftState::Uncertain
            || record
                .chatgpt_attempt
                .as_ref()
                .and_then(|a| a.ticket.as_deref())
                != Some(ticket)
        {
            return Err(conflict());
        }
        if record
            .extra
            .get("bindingApproval")
            .is_some_and(|previous| previous == digest)
        {
            return Ok(());
        }
        record.extra.insert("bindingApproval".into(), digest.into());
        save(&dir, &guard, &record)
    }
}
