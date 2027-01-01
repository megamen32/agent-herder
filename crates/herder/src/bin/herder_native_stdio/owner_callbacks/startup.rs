use super::*;

pub(super) fn start(bindings: &Weak<Roster<BoundOwner>>) {
    if let Some(owners) = snapshot(bindings) {
        enable_wal(owners.iter().map(|b| b.as_ref()));
    }
}

/// Enables WAL once per authority database. A failure keeps the current
/// journal mode: the owners still serve, only the log says so.
pub(super) fn enable_wal<'a>(owners: impl Iterator<Item = &'a BoundOwner>) {
    let mut databases = HashSet::new();
    for p in owners
        .map(|b| &b.policy)
        .filter(|p| databases.insert(&p.db))
    {
        if ScopedAuthority::new(p.db.clone(), p.gate.clone(), p.generation.clone())
            .and_then(|authority| {
                authority.enable_wal()?;
                authority.start_receipt_index();
                Ok(())
            })
            .is_err()
        {
            herder::application::log_queue::line(format!("authority: WAL unavailable; retaining current journal mode"));
        }
    }
}
