use super::*;

pub(super) fn start(bindings: &Weak<Roster<BoundOwner>>) {
    if let Some(owners) = snapshot(bindings) {
        enable_wal(owners.iter().map(|b| b.as_ref()));
    }
    let cloud_bindings = bindings.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(owners) = snapshot(&cloud_bindings) else {
                break;
            };
            // A restart can pick a different primary if an adapter is offline.
            let mut authorities = std::collections::HashSet::new();
            for owner in owners
                .iter()
                .filter(|owner| authorities.insert(&owner.policy.db))
            {
                owner.server.poll_codex_cloud().await;
            }
        }
    });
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
