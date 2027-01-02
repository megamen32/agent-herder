use super::*;
use herder::application::session_search_budget;
use std::time::{Duration, Instant};

/// Keep most of the admitted lifetime available for producing the answer:
/// observation, the fresh ACL pass, FTS and (if requested) vector search.
const DISCOVERY_TIME: Duration = Duration::from_secs(1);

pub(super) fn search_corpus(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
) -> ReadResult<Corpus> {
    let authority = ScopedAuthority::new(
        policy.db.clone(),
        policy.gate.clone(),
        policy.generation.clone(),
    )
    .map_err(|_| "scope_unavailable")?;
    let reader = checked_store(
        policy,
        || authority.list_read().map_err(|_| "scope_unavailable"),
        |r| r.connection(),
    )?;
    let db = reader.connection();
    let now = Instant::now();
    let caller = session_search_budget::current();
    let remaining = caller
        .as_ref()
        .map_or(DISCOVERY_TIME, |b| b.remaining().unwrap_or_default() / 4);
    let deadline = now + DISCOVERY_TIME.min(remaining);
    let slice = caller.map(|b| b.capped_at(deadline));
    // ListRead's reader lease clears the progress handler on drop.
    let stop = slice.clone();
    db.progress_handler(
        1_000,
        Some(move || {
            Instant::now() >= deadline || stop.as_ref().is_some_and(|b| b.remaining().is_none())
        }),
    )
    .map_err(|_| "scope_unavailable")?;
    let expired =
        || Instant::now() >= deadline || slice.as_ref().is_some_and(|b| b.remaining().is_none());
    let grants = match policy.list_grants(db, identity, instance) {
        Ok(grants) => grants,
        Err("policy_unavailable:sqlite_interrupted") if expired() => {
            return Ok(Corpus {
                sessions: Vec::new(),
                truncated: true,
            });
        }
        Err(code) => return Err(code),
    };
    let mut ranked = Vec::new();
    let truncated = herder::rag::scope::walk_registration_candidates(
        db,
        &policy.principal.0,
        instance,
        &policy.generation,
        expired,
        |session, native, rowid| {
            let Some(grant) = grants(&session)? else {
                return Ok(());
            };
            let (address, _) = reader
                .resolve(identity, &[grant], &session, instance)
                .map_err(|err| {
                    if matches!(err, herder::application::scoped_stop::GateError::Busy) {
                        "scope_busy"
                    } else {
                        "scope_unavailable"
                    }
                })?;
            if address.native_session_id != native {
                return Err("scope_unavailable");
            }
            ranked.push((rowid, (session, address)));
            Ok(())
        },
    )?;
    // The paging order is an immutable key, not freshness. Preserve newest
    // first among visited members for the existing bounded native refresh.
    ranked.sort_unstable_by_key(|(rowid, _)| std::cmp::Reverse(*rowid));
    Ok(Corpus {
        sessions: ranked.into_iter().map(|(_, binding)| binding).collect(),
        truncated,
    })
}
