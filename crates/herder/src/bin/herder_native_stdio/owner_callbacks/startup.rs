use super::*;

pub(super) fn start(bindings: &Weak<Vec<BoundOwner>>) {
    if let Some(owners) = bindings.upgrade() {
        let mut databases = HashSet::new();
        for p in owners
            .iter()
            .map(|b| &b.policy)
            .filter(|p| databases.insert(&p.db))
        {
            if ScopedAuthority::new(p.db.clone(), p.gate.clone(), p.generation.clone())
                .and_then(|authority| authority.enable_wal())
                .is_err()
            {
                herder::application::log_queue::line(format!("authority: WAL unavailable; retaining current journal mode"));
            }
        }
    }
    let cloud_bindings = bindings.clone();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let Some(owners) = cloud_bindings.upgrade() else {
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
