use super::*;

pub(super) fn start(bindings: &Weak<Roster<BoundOwner>>) {
    if let Some(owners) = snapshot(bindings) {
        start_indexes(owners.iter().map(|b| b.as_ref()));
    }
}

/// Starts optional receipt indexes after serving admission, once per database.
pub(super) fn start_indexes<'a>(owners: impl Iterator<Item = &'a BoundOwner>) {
    let mut databases = HashSet::new();
    for p in owners
        .map(|b| &b.policy)
        .filter(|p| databases.insert(&p.db))
    {
        match ScopedAuthority::new(p.db.clone(), p.gate.clone(), p.generation.clone()) {
            Ok(authority) => authority.start_receipt_index(),
            Err(_) => herder::application::log_queue::line("authority: receipt index unavailable"),
        }
    }
}
